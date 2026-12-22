// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Native storage layer: SQLite metadata catalog and SHA-256 content-addressable blobs.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::cas::CasStore;
use crate::error::CoreError;
use crate::media::{self, MediaKind};
use crate::project::{MediaAsset, PingInfo, Project, StudioSettings};

/// Environment variable overriding the studio storage root directory.
pub const DATA_DIR_ENV: &str = "REELMOGUL_DATA_DIR";

const SCHEMA_VERSION: i32 = 12;

/// Thread-safe native studio metadata store backed by SQLite (WAL + FULL sync)
/// and a SHA-256 content-addressable blob store.
pub struct StudioStore {
    pub(crate) data_dir: PathBuf,
    pub(crate) cas: CasStore,
    pub(crate) conn: Mutex<Connection>,
    /// Lets the offline demo provider count as connected (and pass the
    /// onboarding gate). Seeded from `REELMOGUL_DEMO_PROVIDERS=1`; tests set
    /// it directly. Never settable through the API.
    pub(crate) demo_providers: std::sync::atomic::AtomicBool,
    /// Per-provider base URL overrides (tests point adapters at mock servers).
    pub(crate) base_url_overrides: Mutex<std::collections::BTreeMap<String, String>>,
    /// How long a foreground request waits on remote work, in ms.
    pub(crate) foreground_wait_ms: std::sync::atomic::AtomicU64,
    /// Remote jobs currently being polled by this process.
    pub(crate) active_polls: Mutex<std::collections::HashSet<String>>,
    /// Render batches with a live runner (one runner per batch).
    pub(crate) active_batches: Mutex<std::collections::HashSet<String>>,
    /// Serializes the read-then-write steps of casting a face.
    pub(crate) casting_gate: Mutex<()>,
    /// Paid work this process has in hand, by key (see [`InHand`]).
    pub(crate) active_work: Mutex<std::collections::HashSet<String>>,
    /// Opt-in replay cache for identical generation requests (film test
    /// loop only; never enabled by the app).
    pub(crate) generation_cache: Mutex<Option<PathBuf>>,
}

/// A piece of paid work in hand in this process, so a second click, a
/// second window or a background pass does not start (and pay for) the same
/// thing again. Released when dropped. It does not outlive the process:
/// work cut short by a restart is settled when the studio next opens.
pub(crate) struct InHand<'a> {
    store: &'a StudioStore,
    key: String,
}

impl Drop for InHand<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.store.active_work.lock() {
            active.remove(&self.key);
        }
    }
}

impl StudioStore {
    /// Takes `key` in hand, or `None` when it already is.
    pub(crate) fn take_in_hand(&self, key: String) -> Option<InHand<'_>> {
        let mut active = self.active_work.lock().ok()?;
        // The guard is built only on success: dropping one releases the key
        // and takes this lock.
        if !active.insert(key.clone()) {
            return None;
        }
        drop(active);
        Some(InHand { store: self, key })
    }

    pub(crate) fn in_hand(&self, key: &str) -> bool {
        self.active_work.lock().is_ok_and(|a| a.contains(key))
    }
}

/// Maximum decoded size accepted by base64 media upload (48 MiB).
pub const MAX_BASE64_UPLOAD_BYTES: usize = 48 * 1024 * 1024;

static STAGING_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn next_staging_path(data_dir: &Path, prefix: &str, ext: &str) -> PathBuf {
    let seq = STAGING_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let pid = std::process::id();
    let clean_ext = ext.trim_start_matches('.');
    if clean_ext.is_empty() {
        data_dir
            .join("staging")
            .join(format!("{prefix}-{pid}-{seq}"))
    } else {
        data_dir
            .join("staging")
            .join(format!("{prefix}-{pid}-{seq}.{clean_ext}"))
    }
}

impl StudioStore {
    /// Opens or initializes a studio store using `REELMOGUL_DATA_DIR` if set,
    /// or the platform default user data directory otherwise.
    pub fn open_default() -> Result<Self, CoreError> {
        let dir = resolve_default_data_dir()?;
        Self::open_in_dir(dir)
    }

    /// Opens or initializes a studio store rooted at `data_dir`.
    pub fn open_in_dir(data_dir: impl AsRef<Path>) -> Result<Self, CoreError> {
        let data_dir = data_dir.as_ref().to_path_buf();
        fs::create_dir_all(&data_dir)?;

        let cas = CasStore::open(&data_dir)?;
        let _ = cas.clean_staging();

        let db_path = data_dir.join("studio.sqlite");
        let mut conn = Connection::open(&db_path)?;

        // Configure busy_timeout BEFORE pragmas that acquire write locks (such as WAL).
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;

        migrate(&mut conn)?;

        // Crash-recovery reconciliation. Jobs the provider already accepted
        // (remote_json set) stay 'running' and are resumed by
        // `StudioStore::resume_remote_jobs`. Jobs interrupted before the
        // provider confirmed are failed and retryable; if they were paid the
        // provider may still have charged, so their cost is marked unknown
        // rather than blindly resubmitted.
        let reconciled_at = unix_millis().to_string();
        conn.execute(
            "UPDATE generation_jobs
             SET status = 'failed',
                 error_message = 'Interrupted by studio restart before the provider confirmed — click Retry to run again',
                 cost_unknown = CASE WHEN estimated_cost_cents > 0 THEN 1 ELSE 0 END,
                 completed_at_ms = ?1
             WHERE status IN ('queued', 'running') AND remote_json IS NULL",
            params![reconciled_at],
        )?;
        // A headshot or a reading whose shoot died with the process (no job
        // yet, or a job just failed above) will never land: say so now, so
        // it can be shot again. One still running at the service keeps its
        // job and lands when that finishes.
        for table in ["casting_candidates", "voice_auditions"] {
            conn.execute(
                &format!(
                    "UPDATE {table}
                     SET state = 'failed',
                         error = 'The studio closed before this was finished. Shoot it again.'
                     WHERE state = 'pending' AND asset_id IS NULL
                       AND NOT EXISTS (SELECT 1 FROM generation_jobs j
                                       WHERE j.target_id = {table}.id
                                         AND j.status IN ('queued', 'running'))"
                ),
                [],
            )?;
        }

        Ok(Self {
            data_dir,
            cas,
            conn: Mutex::new(conn),
            demo_providers: std::sync::atomic::AtomicBool::new(
                crate::generation::demo_providers_enabled(),
            ),
            base_url_overrides: Mutex::new(std::collections::BTreeMap::new()),
            foreground_wait_ms: std::sync::atomic::AtomicU64::new(
                crate::generation::DEFAULT_FOREGROUND_WAIT_MS,
            ),
            active_polls: Mutex::new(std::collections::HashSet::new()),
            active_batches: Mutex::new(std::collections::HashSet::new()),
            active_work: Mutex::new(std::collections::HashSet::new()),
            casting_gate: Mutex::new(()),
            generation_cache: Mutex::new(None),
        })
    }

    /// Returns the resolved root directory for this store.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Returns a reference to the underlying SHA-256 content-addressable store.
    pub fn cas(&self) -> &CasStore {
        &self.cas
    }

    /// Resolves the on-disk path and MIME type for a stored blob digest.
    pub fn resolve_blob(&self, sha256: &str) -> Result<(PathBuf, String), CoreError> {
        let path = self.cas.blob_path(sha256)?;
        if !path.is_file() {
            return Err(CoreError::NotFound(format!("blob {sha256}")));
        }

        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mime: Option<String> = conn
            .query_row(
                "SELECT mime_type FROM media_assets WHERE blob_sha256 = ?1 LIMIT 1",
                params![sha256],
                |row| row.get(0),
            )
            .optional()?;

        if let Some(mime) = mime {
            return Ok((path, mime));
        }

        let is_thumb: bool = conn
            .query_row(
                "SELECT 1 FROM media_assets WHERE thumbnail_sha256 = ?1 LIMIT 1",
                params![sha256],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);

        if is_thumb {
            return Ok((path, "image/jpeg".to_string()));
        }

        Ok((path, "application/octet-stream".to_string()))
    }

    /// Returns engine status and current persisted project/asset counts.
    pub fn ping(&self) -> Result<PingInfo, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let project_count: i64 =
            conn.query_row("SELECT COUNT(*) FROM projects", [], |row| row.get(0))?;
        let asset_count: i64 =
            conn.query_row("SELECT COUNT(*) FROM media_assets", [], |row| row.get(0))?;

        Ok(PingInfo {
            status: "ok".to_string(),
            version: crate::version().to_string(),
            data_dir: self.data_dir.display().to_string(),
            project_count: u32::try_from(project_count).unwrap_or(u32::MAX),
            asset_count: u32::try_from(asset_count).unwrap_or(u32::MAX),
            media_base_url: String::new(),
        })
    }

    /// Generates a cryptographically random lowercase hex token (`num_bytes * 2` hex chars).
    pub fn random_hex_token(&self, num_bytes: u32) -> Result<String, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let token: String = conn.query_row(
            "SELECT lower(hex(randomblob(?1)))",
            params![num_bytes],
            |row| row.get(0),
        )?;
        Ok(token)
    }

    /// Loads persisted studio preferences, falling back to defaults for unset keys.
    pub fn get_settings(&self) -> Result<StudioSettings, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut settings = StudioSettings::default();
        let mut stmt = conn.prepare("SELECT key, value FROM studio_settings")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (k, v) = row?;
            match k.as_str() {
                "theme" if v == "dark" || v == "light" => settings.theme = v,
                "ai_mode" if is_known_ai_mode(&v) => {
                    settings.ai_mode = v;
                }
                "onboarding_completed" => settings.onboarding_completed = v == "true",
                _ => {}
            }
        }
        Ok(settings)
    }

    /// Validates and persists studio preferences.
    pub fn update_settings(&self, next: StudioSettings) -> Result<StudioSettings, CoreError> {
        if next.theme != "dark" && next.theme != "light" {
            return Err(CoreError::InvalidInput(format!(
                "unsupported theme: {}",
                next.theme
            )));
        }
        // Setup completion is owned by complete_onboarding: a settings save
        // can neither finish setup nor (from a stale UI) un-finish it.
        let stored_onboarding = self.get_settings()?.onboarding_completed;
        if next.onboarding_completed && !stored_onboarding {
            return Err(CoreError::InvalidInput(
                "First-run setup finishes only after writing and images are proven working (complete_onboarding).".to_string(),
            ));
        }
        if !is_known_ai_mode(&next.ai_mode) {
            return Err(CoreError::InvalidInput(format!(
                "unsupported ai_mode: {}",
                next.ai_mode
            )));
        }

        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction()?;
        for (k, v) in [
            ("theme", next.theme.as_str()),
            ("ai_mode", next.ai_mode.as_str()),
        ] {
            tx.execute(
                "INSERT INTO studio_settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![k, v],
            )?;
        }
        tx.commit()?;
        Ok(StudioSettings {
            onboarding_completed: stored_onboarding,
            ..next
        })
    }

    /// Creates and persists a new project with a validated non-empty name.
    pub fn create_project(&self, name: &str) -> Result<Project, CoreError> {
        self.create_project_with_description(name, "")
    }

    /// Creates and persists a new project with name and optional premise/description.
    pub fn create_project_with_description(
        &self,
        name: &str,
        description: &str,
    ) -> Result<Project, CoreError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(CoreError::InvalidInput(
                "project name must not be empty".to_string(),
            ));
        }
        let desc = description.trim().to_string();

        let now_ms = unix_millis();
        let created_at_ms = now_ms.to_string();

        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let id = next_id(&conn, "proj", now_ms)?;

        conn.execute(
            "INSERT INTO projects (id, name, description, cover_asset_id, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, NULL, ?4, ?4)",
            params![id, trimmed, desc, created_at_ms],
        )?;

        Ok(Project {
            id,
            name: trimmed.to_string(),
            description: desc,
            cover_asset_id: None,
            created_at_ms,
        })
    }

    /// Lists all persisted projects ordered from oldest to newest.
    pub fn list_projects(&self) -> Result<Vec<Project>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT id, name, description, cover_asset_id, created_at_ms
             FROM projects ORDER BY rowid ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(Project {
                id: row.get(0)?,
                name: row.get(1)?,
                description: row.get(2)?,
                cover_asset_id: row.get(3)?,
                created_at_ms: row.get(4)?,
            })
        })?;

        let mut projects = Vec::new();
        for row in rows {
            projects.push(row?);
        }
        Ok(projects)
    }

    /// Streams a file from `src_path` into the SHA-256 CAS, probes media metadata,
    /// generates a preview thumbnail for image/video files, and commits a `MediaAsset`.
    pub fn import_media_file(
        &self,
        src_path: impl AsRef<Path>,
        project_id: Option<&str>,
        source: &str,
        provenance_json: &str,
    ) -> Result<MediaAsset, CoreError> {
        let src_path = src_path.as_ref();
        let filename = src_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("asset.bin");
        self.import_media_file_as(src_path, filename, project_id, source, provenance_json)
    }

    pub(crate) fn import_media_file_as(
        &self,
        src_path: &Path,
        display_filename: &str,
        project_id: Option<&str>,
        source: &str,
        provenance_json: &str,
    ) -> Result<MediaAsset, CoreError> {
        if !src_path.is_file() {
            return Err(CoreError::NotFound(format!(
                "media file not found: {}",
                src_path.display()
            )));
        }

        let filename = display_filename.to_string();

        // Validate & probe media BEFORE ingesting into CAS so corrupt files never
        // leave unreferenced blobs behind.
        let probe = media::probe_media(src_path, &filename)?;
        let stored = self.cas.ingest_file(src_path)?;
        let blob_path = self.cas.blob_path(&stored.sha256)?;

        let thumbnail_sha256 = if matches!(probe.kind, MediaKind::Image | MediaKind::Video) {
            let thumb_tmp = next_staging_path(&self.data_dir, "thumb", "jpg");
            let res = media::generate_thumbnail(&blob_path, &thumb_tmp)
                .and_then(|()| self.cas.ingest_file(&thumb_tmp))
                .map(|b| b.sha256);
            let _ = fs::remove_file(&thumb_tmp);
            res.ok()
        } else {
            None
        };

        let now_ms = unix_millis();
        let created_at_ms = now_ms.to_string();
        let byte_size = stored.byte_size.to_string();

        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let id = next_id(&conn, "asset", now_ms)?;

        conn.execute(
            "INSERT INTO media_assets (
                id, project_id, blob_sha256, thumbnail_sha256, kind, mime_type,
                filename, byte_size, width, height, duration_ms, source,
                provenance_json, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                id,
                project_id,
                stored.sha256,
                thumbnail_sha256,
                probe.kind.as_str(),
                probe.mime_type,
                filename,
                i64::try_from(stored.byte_size).unwrap_or(i64::MAX),
                probe.width,
                probe.height,
                probe.duration_ms,
                source,
                provenance_json,
                created_at_ms,
            ],
        )?;

        Ok(MediaAsset {
            id,
            project_id: project_id.map(str::to_string),
            blob_sha256: stored.sha256,
            thumbnail_sha256,
            kind: probe.kind,
            mime_type: probe.mime_type,
            filename,
            byte_size,
            width: probe.width,
            height: probe.height,
            duration_ms: probe.duration_ms,
            source: source.to_string(),
            created_at_ms,
        })
    }

    /// Decodes base64-encoded media bytes, ingests them into CAS, probes metadata,
    /// generates a thumbnail if applicable, and persists a `MediaAsset`.
    pub fn import_media_base64(
        &self,
        filename: &str,
        data_base64: &str,
        project_id: Option<&str>,
        source: &str,
        provenance_json: &str,
    ) -> Result<MediaAsset, CoreError> {
        use base64::Engine as _;

        let safe_name = Path::new(filename)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.trim().is_empty())
            .ok_or_else(|| CoreError::InvalidInput("filename must not be empty".to_string()))?;

        // Strip optional data URL prefix (e.g. "data:image/png;base64,...").
        let raw_b64 = data_base64
            .split_once(',')
            .map_or(data_base64, |(_, rhs)| rhs)
            .trim();
        let max_b64_len = (MAX_BASE64_UPLOAD_BYTES / 3 + 2) * 4;
        if raw_b64.len() > max_b64_len {
            return Err(CoreError::InvalidInput(format!(
                "uploaded file exceeds {} MiB limit",
                MAX_BASE64_UPLOAD_BYTES / (1024 * 1024)
            )));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(raw_b64)
            .map_err(|e| CoreError::InvalidInput(format!("invalid base64 media payload: {e}")))?;
        if bytes.is_empty() {
            return Err(CoreError::InvalidInput(
                "uploaded media file is empty".to_string(),
            ));
        }
        if bytes.len() > MAX_BASE64_UPLOAD_BYTES {
            return Err(CoreError::InvalidInput(format!(
                "uploaded file exceeds {} MiB limit",
                MAX_BASE64_UPLOAD_BYTES / (1024 * 1024)
            )));
        }

        let ext = Path::new(safe_name)
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| e.bytes().all(|b| b.is_ascii_alphanumeric()))
            .unwrap_or("bin");
        let staging_file = next_staging_path(&self.data_dir, "upload", ext);
        fs::write(&staging_file, &bytes)?;
        let res = self.import_media_file_as(
            &staging_file,
            safe_name,
            project_id,
            source,
            provenance_json,
        );
        let _ = fs::remove_file(&staging_file);
        res
    }

    /// Generates a deterministic 2-second H.264+AAC demo clip via FFmpeg and
    /// ingests it into the CAS & SQLite catalog (zero API keys required).
    pub fn create_demo_video_asset(
        &self,
        project_id: Option<&str>,
        label: &str,
        color_hex: &str,
    ) -> Result<MediaAsset, CoreError> {
        let slug: String = label
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        let slug = slug.trim_matches('-');
        let filename = if slug.is_empty() {
            "demo-clip.mp4".to_string()
        } else {
            format!("{slug}.mp4")
        };

        let tmp = next_staging_path(&self.data_dir, "demo", "mp4");
        let gen_res = media::generate_demo_video(&tmp, color_hex, 2.0, 440);
        let asset_res = gen_res.and_then(|()| {
            self.import_media_file_as(
                &tmp,
                &filename,
                project_id,
                "demo",
                &serde_json::json!({ "generator": "procedural-demo", "label": label }).to_string(),
            )
        });
        let _ = fs::remove_file(&tmp);
        asset_res
    }

    /// One media asset by id, if it exists.
    pub(crate) fn media_asset(&self, asset_id: &str) -> Result<Option<MediaAsset>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT id, project_id, blob_sha256, thumbnail_sha256, kind, mime_type,
                    filename, byte_size, width, height, duration_ms, source, created_at_ms
             FROM media_assets WHERE id = ?1",
        )?;
        let mut rows = stmt.query_map(params![asset_id], map_media_asset_row)?;
        rows.next().transpose()?.transpose()
    }

    /// Lists media assets, optionally filtered to a single project (`Some(id)`),
    /// or all studio assets (`None`).
    pub fn list_media_assets(
        &self,
        project_id: Option<&str>,
    ) -> Result<Vec<MediaAsset>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut assets = Vec::new();

        if let Some(pid) = project_id {
            let mut stmt = conn.prepare(
                "SELECT id, project_id, blob_sha256, thumbnail_sha256, kind, mime_type,
                        filename, byte_size, width, height, duration_ms, source, created_at_ms
                 FROM media_assets
                 WHERE project_id = ?1
                    OR id IN (
                        SELECT target_id FROM project_attachments
                        WHERE project_id = ?1 AND target_type = 'asset'
                    )
                 ORDER BY rowid DESC",
            )?;
            let rows = stmt.query_map(params![pid], map_media_asset_row)?;
            for r in rows {
                assets.push(r??);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, project_id, blob_sha256, thumbnail_sha256, kind, mime_type,
                        filename, byte_size, width, height, duration_ms, source, created_at_ms
                 FROM media_assets ORDER BY rowid DESC",
            )?;
            let rows = stmt.query_map([], map_media_asset_row)?;
            for r in rows {
                assets.push(r??);
            }
        }

        Ok(assets)
    }
}

fn map_media_asset_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<MediaAsset, CoreError>> {
    let id: String = row.get(0)?;
    let project_id: Option<String> = row.get(1)?;
    let blob_sha256: String = row.get(2)?;
    let thumbnail_sha256: Option<String> = row.get(3)?;
    let kind_str: String = row.get(4)?;
    let mime_type: String = row.get(5)?;
    let filename: String = row.get(6)?;
    let byte_size: i64 = row.get(7)?;
    let width: Option<u32> = row.get(8)?;
    let height: Option<u32> = row.get(9)?;
    let duration_ms: Option<u32> = row.get(10)?;
    let source: String = row.get(11)?;
    let created_at_ms: String = row.get(12)?;

    Ok(MediaKind::parse(&kind_str).map(|kind| MediaAsset {
        id,
        project_id,
        blob_sha256,
        thumbnail_sha256,
        kind,
        mime_type,
        filename,
        byte_size: byte_size.max(0).to_string(),
        width,
        height,
        duration_ms,
        source,
        created_at_ms,
    }))
}

pub(crate) fn next_id(conn: &Connection, prefix: &str, now_ms: u128) -> Result<String, CoreError> {
    let entropy: String =
        conn.query_row("SELECT lower(hex(randomblob(8)))", [], |row| row.get(0))?;
    Ok(format!("{prefix}-{now_ms}-{entropy}"))
}

fn migrate(conn: &mut Connection) -> Result<(), CoreError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current: i32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;

    if current > SCHEMA_VERSION {
        return Err(CoreError::UnsupportedSchemaVersion {
            found: current,
            supported: SCHEMA_VERSION,
        });
    }

    if current < 1 {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS projects (
                 id TEXT PRIMARY KEY,
                 name TEXT NOT NULL,
                 created_at_ms TEXT NOT NULL
             );
             PRAGMA user_version = 1;",
        )?;
    }

    if current < 2 {
        tx.execute_batch(
            "ALTER TABLE projects ADD COLUMN description TEXT NOT NULL DEFAULT '';
             ALTER TABLE projects ADD COLUMN cover_asset_id TEXT;
             ALTER TABLE projects ADD COLUMN updated_at_ms TEXT NOT NULL DEFAULT '';
             UPDATE projects SET updated_at_ms = created_at_ms WHERE updated_at_ms = '';

             CREATE TABLE IF NOT EXISTS studio_settings (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );

             CREATE TABLE IF NOT EXISTS media_assets (
                 id TEXT PRIMARY KEY,
                 project_id TEXT REFERENCES projects(id) ON DELETE SET NULL,
                 blob_sha256 TEXT NOT NULL,
                 thumbnail_sha256 TEXT,
                 kind TEXT NOT NULL,
                 mime_type TEXT NOT NULL,
                 filename TEXT NOT NULL,
                 byte_size INTEGER NOT NULL,
                 width INTEGER,
                 height INTEGER,
                 duration_ms INTEGER,
                 source TEXT NOT NULL,
                 provenance_json TEXT NOT NULL DEFAULT '{}',
                 created_at_ms TEXT NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_media_assets_project ON media_assets(project_id);
             CREATE INDEX IF NOT EXISTS idx_media_assets_blob ON media_assets(blob_sha256);
             CREATE INDEX IF NOT EXISTS idx_media_assets_thumb ON media_assets(thumbnail_sha256);

             PRAGMA user_version = 2;",
        )?;
    }

    if current < 3 {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS provider_configs (
                 provider_id TEXT PRIMARY KEY,
                 base_url TEXT NOT NULL DEFAULT '',
                 enabled INTEGER NOT NULL DEFAULT 1,
                 updated_at_ms TEXT NOT NULL DEFAULT ''
             );

             CREATE TABLE IF NOT EXISTS modality_routes (
                 modality TEXT PRIMARY KEY,
                 provider_id TEXT NOT NULL,
                 model_id TEXT NOT NULL,
                 updated_at_ms TEXT NOT NULL DEFAULT ''
             );

             CREATE TABLE IF NOT EXISTS generation_jobs (
                 id TEXT PRIMARY KEY,
                 project_id TEXT REFERENCES projects(id) ON DELETE SET NULL,
                 target_kind TEXT NOT NULL,
                 target_id TEXT,
                 modality TEXT NOT NULL,
                 provider_id TEXT NOT NULL,
                 model_id TEXT NOT NULL,
                 prompt TEXT NOT NULL,
                 params_json TEXT NOT NULL DEFAULT '{}',
                 status TEXT NOT NULL,
                 estimated_cost_cents INTEGER NOT NULL DEFAULT 0,
                 actual_cost_cents INTEGER,
                 output_asset_id TEXT REFERENCES media_assets(id) ON DELETE SET NULL,
                 output_text TEXT,
                 error_message TEXT,
                 created_at_ms TEXT NOT NULL,
                 started_at_ms TEXT,
                 completed_at_ms TEXT
             );

             CREATE INDEX IF NOT EXISTS idx_jobs_project ON generation_jobs(project_id);
             CREATE INDEX IF NOT EXISTS idx_jobs_status ON generation_jobs(status);
             CREATE INDEX IF NOT EXISTS idx_jobs_created ON generation_jobs(created_at_ms);

             PRAGMA user_version = 3;",
        )?;
    }

    if current < 4 {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS library_elements (
                 id TEXT PRIMARY KEY,
                 scope TEXT NOT NULL,
                 project_id TEXT REFERENCES projects(id) ON DELETE CASCADE,
                 kind TEXT NOT NULL,
                 name TEXT NOT NULL,
                 description TEXT NOT NULL DEFAULT '',
                 prompt_notes TEXT NOT NULL DEFAULT '',
                 current_revision INTEGER NOT NULL DEFAULT 1,
                 lifecycle TEXT NOT NULL DEFAULT 'draft',
                 created_at_ms TEXT NOT NULL,
                 updated_at_ms TEXT NOT NULL
             );

             CREATE TABLE IF NOT EXISTS element_revisions (
                 id TEXT PRIMARY KEY,
                 element_id TEXT NOT NULL REFERENCES library_elements(id) ON DELETE CASCADE,
                 revision_number INTEGER NOT NULL,
                 lifecycle TEXT NOT NULL,
                 name TEXT NOT NULL,
                 description TEXT NOT NULL DEFAULT '',
                 prompt_notes TEXT NOT NULL DEFAULT '',
                 created_at_ms TEXT NOT NULL,
                 UNIQUE(element_id, revision_number)
             );

             CREATE TABLE IF NOT EXISTS element_assets (
                 id TEXT PRIMARY KEY,
                 element_id TEXT NOT NULL REFERENCES library_elements(id) ON DELETE CASCADE,
                 revision_number INTEGER NOT NULL,
                 asset_id TEXT NOT NULL REFERENCES media_assets(id) ON DELETE CASCADE,
                 angle_label TEXT NOT NULL DEFAULT 'Reference',
                 is_cover INTEGER NOT NULL DEFAULT 0,
                 sort_order INTEGER NOT NULL DEFAULT 0,
                 created_at_ms TEXT NOT NULL
             );

             CREATE TABLE IF NOT EXISTS collections (
                 id TEXT PRIMARY KEY,
                 scope TEXT NOT NULL,
                 project_id TEXT REFERENCES projects(id) ON DELETE CASCADE,
                 name TEXT NOT NULL,
                 description TEXT NOT NULL DEFAULT '',
                 created_at_ms TEXT NOT NULL,
                 updated_at_ms TEXT NOT NULL
             );

             CREATE TABLE IF NOT EXISTS collection_items (
                 id TEXT PRIMARY KEY,
                 collection_id TEXT NOT NULL REFERENCES collections(id) ON DELETE CASCADE,
                 item_type TEXT NOT NULL,
                 item_id TEXT NOT NULL,
                 sort_order INTEGER NOT NULL DEFAULT 0,
                 created_at_ms TEXT NOT NULL,
                 UNIQUE(collection_id, item_type, item_id)
             );

             CREATE TABLE IF NOT EXISTS project_attachments (
                 id TEXT PRIMARY KEY,
                 project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                 target_type TEXT NOT NULL,
                 target_id TEXT NOT NULL,
                 pinned_revision INTEGER,
                 created_at_ms TEXT NOT NULL,
                 UNIQUE(project_id, target_type, target_id)
             );

             CREATE TABLE IF NOT EXISTS creative_directions (
                 id TEXT PRIMARY KEY,
                 project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                 scope_kind TEXT NOT NULL,
                 scope_id TEXT NOT NULL,
                 preset_id TEXT,
                 visual_style TEXT NOT NULL DEFAULT '',
                 lighting TEXT NOT NULL DEFAULT '',
                 color_palette TEXT NOT NULL DEFAULT '',
                 camera_grammar TEXT NOT NULL DEFAULT '',
                 lens_language TEXT NOT NULL DEFAULT '',
                 pacing TEXT NOT NULL DEFAULT '',
                 audio_mood TEXT NOT NULL DEFAULT '',
                 negative_prompt TEXT NOT NULL DEFAULT '',
                 revision INTEGER NOT NULL DEFAULT 1,
                 updated_at_ms TEXT NOT NULL,
                 UNIQUE(project_id, scope_kind, scope_id)
             );

             CREATE TABLE IF NOT EXISTS project_bibles (
                 project_id TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
                 logline TEXT NOT NULL DEFAULT '',
                 world_rules TEXT NOT NULL DEFAULT '',
                 character_relationships TEXT NOT NULL DEFAULT '',
                 continuity_notes TEXT NOT NULL DEFAULT '',
                 episode_arc TEXT NOT NULL DEFAULT '',
                 updated_at_ms TEXT NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_elements_scope ON library_elements(scope, project_id);
             CREATE INDEX IF NOT EXISTS idx_element_assets_rev ON element_assets(element_id, revision_number);
             CREATE INDEX IF NOT EXISTS idx_element_assets_asset ON element_assets(asset_id);
             CREATE INDEX IF NOT EXISTS idx_collections_scope ON collections(scope, project_id);
             CREATE INDEX IF NOT EXISTS idx_attachments_project ON project_attachments(project_id);
             CREATE INDEX IF NOT EXISTS idx_attachments_target ON project_attachments(target_type, target_id);
             CREATE INDEX IF NOT EXISTS idx_directions_project ON creative_directions(project_id, scope_kind, scope_id);

             PRAGMA user_version = 4;",
        )?;
    }

    if current < 5 {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS videos (
                 id TEXT PRIMARY KEY,
                 project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                 title TEXT NOT NULL,
                 episode_number INTEGER NOT NULL DEFAULT 1,
                 synopsis TEXT NOT NULL DEFAULT '',
                 script_text TEXT NOT NULL DEFAULT '',
                 fps_num INTEGER NOT NULL DEFAULT 24,
                 fps_den INTEGER NOT NULL DEFAULT 1,
                 width INTEGER NOT NULL DEFAULT 640,
                 height INTEGER NOT NULL DEFAULT 360,
                 animatic_asset_id TEXT REFERENCES media_assets(id) ON DELETE SET NULL,
                 created_at_ms TEXT NOT NULL,
                 updated_at_ms TEXT NOT NULL
             );

             CREATE TABLE IF NOT EXISTS scenes (
                 id TEXT PRIMARY KEY,
                 video_id TEXT NOT NULL REFERENCES videos(id) ON DELETE CASCADE,
                 scene_number INTEGER NOT NULL,
                 heading TEXT NOT NULL,
                 location_name TEXT NOT NULL DEFAULT '',
                 time_of_day TEXT NOT NULL DEFAULT '',
                 summary TEXT NOT NULL DEFAULT '',
                 created_at_ms TEXT NOT NULL,
                 updated_at_ms TEXT NOT NULL
             );

             CREATE TABLE IF NOT EXISTS shots (
                 id TEXT PRIMARY KEY,
                 scene_id TEXT NOT NULL REFERENCES scenes(id) ON DELETE CASCADE,
                 video_id TEXT NOT NULL REFERENCES videos(id) ON DELETE CASCADE,
                 shot_number INTEGER NOT NULL,
                 title TEXT NOT NULL,
                 description TEXT NOT NULL DEFAULT '',
                 dialogue_speaker TEXT NOT NULL DEFAULT '',
                 dialogue_line TEXT NOT NULL DEFAULT '',
                 framing TEXT NOT NULL DEFAULT 'Medium',
                 camera_movement TEXT NOT NULL DEFAULT 'Static',
                 lens_mm INTEGER NOT NULL DEFAULT 35,
                 lighting_note TEXT NOT NULL DEFAULT '',
                 duration_ms INTEGER NOT NULL DEFAULT 2500,
                 still_asset_id TEXT REFERENCES media_assets(id) ON DELETE SET NULL,
                 linked_element_ids_json TEXT NOT NULL DEFAULT '[]',
                 linked_collection_ids_json TEXT NOT NULL DEFAULT '[]',
                 is_stale INTEGER NOT NULL DEFAULT 0,
                 stale_reason TEXT,
                 created_at_ms TEXT NOT NULL,
                 updated_at_ms TEXT NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_videos_project ON videos(project_id, episode_number);
             CREATE INDEX IF NOT EXISTS idx_scenes_video ON scenes(video_id, scene_number);
             CREATE INDEX IF NOT EXISTS idx_shots_video ON shots(video_id, shot_number);
             CREATE INDEX IF NOT EXISTS idx_shots_scene ON shots(scene_id, shot_number);

             PRAGMA user_version = 5;",
        )?;
    }

    if current < 6 {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS takes (
                 id TEXT PRIMARY KEY,
                 shot_id TEXT NOT NULL REFERENCES shots(id) ON DELETE CASCADE,
                 video_id TEXT NOT NULL REFERENCES videos(id) ON DELETE CASCADE,
                 modality TEXT NOT NULL,
                 take_number INTEGER NOT NULL,
                 asset_id TEXT NOT NULL REFERENCES media_assets(id) ON DELETE CASCADE,
                 job_id TEXT REFERENCES generation_jobs(id) ON DELETE SET NULL,
                 is_selected INTEGER NOT NULL DEFAULT 0,
                 is_stale INTEGER NOT NULL DEFAULT 0,
                 stale_reason TEXT,
                 duration_ms INTEGER NOT NULL DEFAULT 2500,
                 trim_in_ms INTEGER NOT NULL DEFAULT 0,
                 trim_out_ms INTEGER,
                 notes TEXT NOT NULL DEFAULT '',
                 created_at_ms TEXT NOT NULL
             );

             CREATE TABLE IF NOT EXISTS assemblies (
                 id TEXT PRIMARY KEY,
                 video_id TEXT NOT NULL UNIQUE REFERENCES videos(id) ON DELETE CASCADE,
                 transition_kind TEXT NOT NULL DEFAULT 'cut',
                 transition_ms INTEGER NOT NULL DEFAULT 300,
                 dialogue_gain_db REAL NOT NULL DEFAULT 0.0,
                 music_gain_db REAL NOT NULL DEFAULT -14.0,
                 sfx_gain_db REAL NOT NULL DEFAULT -8.0,
                 music_asset_id TEXT REFERENCES media_assets(id) ON DELETE SET NULL,
                 sfx_asset_id TEXT REFERENCES media_assets(id) ON DELETE SET NULL,
                 master_asset_id TEXT REFERENCES media_assets(id) ON DELETE SET NULL,
                 is_stale INTEGER NOT NULL DEFAULT 0,
                 stale_reason TEXT,
                 updated_at_ms TEXT NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_takes_shot ON takes(shot_id, modality, take_number);
             CREATE UNIQUE INDEX IF NOT EXISTS idx_takes_single_winner ON takes(shot_id, modality) WHERE is_selected = 1;
             CREATE INDEX IF NOT EXISTS idx_takes_video ON takes(video_id, is_selected);
             CREATE INDEX IF NOT EXISTS idx_assemblies_video ON assemblies(video_id);

             PRAGMA user_version = 6;",
        )?;
    }

    if current < 7 {
        // v7: category-based AI services (docs/ai-services.md).
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS task_routes (
                 task TEXT PRIMARY KEY,
                 provider_id TEXT NOT NULL,
                 model_id TEXT NOT NULL,
                 updated_at_ms TEXT NOT NULL DEFAULT ''
             );

             -- Live-discovered model specs per provider (refreshed on verify).
             CREATE TABLE IF NOT EXISTS provider_models (
                 provider_id TEXT NOT NULL,
                 model_id TEXT NOT NULL,
                 spec_json TEXT NOT NULL,
                 refreshed_at_ms TEXT NOT NULL,
                 PRIMARY KEY (provider_id, model_id)
             );

             -- Last verification outcome per provider (connection state for the UI).
             CREATE TABLE IF NOT EXISTS provider_checks (
                 provider_id TEXT PRIMARY KEY,
                 ok INTEGER NOT NULL,
                 message TEXT NOT NULL,
                 failure_kind TEXT,
                 checked_at_ms TEXT NOT NULL
             );

             -- Proof that a gate task really generated (first-run setup).
             CREATE TABLE IF NOT EXISTS onboarding_probes (
                 task TEXT PRIMARY KEY,
                 provider_id TEXT NOT NULL,
                 model_id TEXT NOT NULL,
                 job_id TEXT REFERENCES generation_jobs(id) ON DELETE SET NULL,
                 ok INTEGER NOT NULL,
                 message TEXT NOT NULL DEFAULT '',
                 at_ms TEXT NOT NULL
             );

             ALTER TABLE generation_jobs ADD COLUMN task TEXT NOT NULL DEFAULT '';
             ALTER TABLE generation_jobs ADD COLUMN remote_json TEXT;
             ALTER TABLE generation_jobs ADD COLUMN progress REAL;
             ALTER TABLE generation_jobs ADD COLUMN cost_unknown INTEGER NOT NULL DEFAULT 0;

             ALTER TABLE shots ADD COLUMN sync_strategy TEXT NOT NULL DEFAULT 'auto';

             ALTER TABLE takes ADD COLUMN has_audio INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE takes ADD COLUMN audio_role TEXT NOT NULL DEFAULT 'none';
             ALTER TABLE takes ADD COLUMN use_take_audio INTEGER NOT NULL DEFAULT 1;

             -- Voice casting: a Voice element maps to one voice per provider;
             -- a Character element is cast with one Voice element.
             CREATE TABLE IF NOT EXISTS voice_castings (
                 voice_element_id TEXT NOT NULL REFERENCES library_elements(id) ON DELETE CASCADE,
                 provider_id TEXT NOT NULL,
                 voice_id TEXT NOT NULL,
                 PRIMARY KEY (voice_element_id, provider_id)
             );
             CREATE TABLE IF NOT EXISTS character_voices (
                 character_element_id TEXT PRIMARY KEY REFERENCES library_elements(id) ON DELETE CASCADE,
                 voice_element_id TEXT NOT NULL REFERENCES library_elements(id) ON DELETE CASCADE
             );

             -- Provider id rename: gemini -> google (keychain keys keep GEMINI_API_KEY).
             UPDATE OR IGNORE provider_configs SET provider_id = 'google' WHERE provider_id = 'gemini';
             DELETE FROM provider_configs WHERE provider_id = 'gemini';
             UPDATE generation_jobs SET provider_id = 'google' WHERE provider_id = 'gemini';

             -- Carry modality routes over to production tasks.
             INSERT OR IGNORE INTO task_routes (task, provider_id, model_id, updated_at_ms)
                 SELECT t.task, CASE r.provider_id WHEN 'gemini' THEN 'google' ELSE r.provider_id END,
                        r.model_id, r.updated_at_ms
                 FROM modality_routes r
                 JOIN (SELECT 'text' AS modality, 'screenplay' AS task
                       UNION ALL SELECT 'text', 'director_notes'
                       UNION ALL SELECT 'image', 'design_reference'
                       UNION ALL SELECT 'image', 'storyboard_still'
                       UNION ALL SELECT 'video', 'shot_take'
                       UNION ALL SELECT 'speech', 'dialogue'
                       UNION ALL SELECT 'music', 'score'
                       UNION ALL SELECT 'sfx', 'sound') t ON t.modality = r.modality;

             UPDATE studio_settings SET value = 'google' WHERE key = 'ai_mode' AND value = 'gemini';
             -- First-run setup is now gated on proven text + image generation;
             -- studios set up before v7 go through it once.
             UPDATE studio_settings SET value = 'false' WHERE key = 'onboarding_completed';

             PRAGMA user_version = 7;",
        )?;
    }

    if current < 8 {
        // v8: render batches that hold when a provider can't be paid, provider
        // alerts (out of credits, key revoked) and job notes (fallbacks).
        tx.execute_batch(
            "CREATE TABLE render_batches (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                video_id TEXT NOT NULL,
                task TEXT NOT NULL,
                status TEXT NOT NULL,
                shot_ids_json TEXT NOT NULL,
                done_ids_json TEXT NOT NULL DEFAULT '[]',
                current_shot_id TEXT,
                provider_id TEXT,
                model_id TEXT,
                confirm_paid INTEGER NOT NULL DEFAULT 0,
                hold_json TEXT,
                note TEXT,
                error_message TEXT,
                created_at_ms TEXT NOT NULL,
                updated_at_ms TEXT NOT NULL
             );
             CREATE INDEX render_batches_status ON render_batches(status);
             CREATE TABLE provider_alerts (
                provider_id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                message TEXT NOT NULL,
                at_ms TEXT NOT NULL
             );
             CREATE TABLE project_switch_policy (
                project_id TEXT PRIMARY KEY,
                auto_switch INTEGER NOT NULL DEFAULT 0
             );
             ALTER TABLE generation_jobs ADD COLUMN note TEXT;
             PRAGMA user_version = 8;",
        )?;
    }

    if current < 9 {
        // Voice casting is per model: one service's speech models have
        // disjoint voices, so one voice per service could not name a voice
        // for each. Existing rows keep `model_id = ''`, meaning any model of
        // the service that offers the voice.
        tx.execute_batch(
            "CREATE TABLE voice_castings_v9 (
                 voice_element_id TEXT NOT NULL REFERENCES library_elements(id) ON DELETE CASCADE,
                 provider_id TEXT NOT NULL,
                 model_id TEXT NOT NULL DEFAULT '',
                 voice_id TEXT NOT NULL,
                 PRIMARY KEY (voice_element_id, provider_id, model_id)
             );
             INSERT INTO voice_castings_v9 (voice_element_id, provider_id, model_id, voice_id)
                 SELECT voice_element_id, provider_id, '', voice_id FROM voice_castings;
             DROP TABLE voice_castings;
             ALTER TABLE voice_castings_v9 RENAME TO voice_castings;
             PRAGMA user_version = 9;",
        )?;
    }

    if current < 10 {
        // Scene plan and casting. A shot records how its line is delivered
        // and who decided what is on screen. A character has a sheet (brief
        // and cast state), casting rounds of candidate faces, and voice
        // auditions.
        tx.execute_batch(
            "ALTER TABLE shots ADD COLUMN delivery TEXT NOT NULL DEFAULT '';
             ALTER TABLE shots ADD COLUMN plan_source TEXT NOT NULL DEFAULT 'parser';

             CREATE TABLE character_sheets (
                 element_id TEXT PRIMARY KEY REFERENCES library_elements(id) ON DELETE CASCADE,
                 traits_json TEXT NOT NULL DEFAULT '{}',
                 cast_state TEXT NOT NULL DEFAULT 'uncast',
                 updated_at_ms TEXT NOT NULL
             );
             CREATE TABLE casting_rounds (
                 id TEXT PRIMARY KEY,
                 element_id TEXT NOT NULL REFERENCES library_elements(id) ON DELETE CASCADE,
                 round_number INTEGER NOT NULL,
                 note TEXT NOT NULL DEFAULT '',
                 created_at_ms TEXT NOT NULL,
                 UNIQUE(element_id, round_number)
             );
             CREATE TABLE casting_candidates (
                 id TEXT PRIMARY KEY,
                 round_id TEXT NOT NULL REFERENCES casting_rounds(id) ON DELETE CASCADE,
                 element_id TEXT NOT NULL REFERENCES library_elements(id) ON DELETE CASCADE,
                 slot INTEGER NOT NULL,
                 job_id TEXT REFERENCES generation_jobs(id) ON DELETE SET NULL,
                 asset_id TEXT REFERENCES media_assets(id) ON DELETE SET NULL,
                 reference_asset_id TEXT REFERENCES media_assets(id) ON DELETE SET NULL,
                 state TEXT NOT NULL DEFAULT 'pending',
                 error TEXT NOT NULL DEFAULT '',
                 created_at_ms TEXT NOT NULL
             );
             CREATE INDEX idx_casting_candidates_round ON casting_candidates(round_id, slot);
             CREATE INDEX idx_casting_candidates_job ON casting_candidates(job_id);
             CREATE TABLE voice_auditions (
                 id TEXT PRIMARY KEY,
                 element_id TEXT NOT NULL REFERENCES library_elements(id) ON DELETE CASCADE,
                 provider_id TEXT NOT NULL,
                 model_id TEXT NOT NULL,
                 voice_id TEXT NOT NULL,
                 line TEXT NOT NULL DEFAULT '',
                 job_id TEXT REFERENCES generation_jobs(id) ON DELETE SET NULL,
                 asset_id TEXT REFERENCES media_assets(id) ON DELETE SET NULL,
                 state TEXT NOT NULL DEFAULT 'pending',
                 error TEXT NOT NULL DEFAULT '',
                 created_at_ms TEXT NOT NULL
             );
             CREATE INDEX idx_voice_auditions_element ON voice_auditions(element_id, created_at_ms);
             CREATE INDEX idx_voice_auditions_job ON voice_auditions(job_id);
             PRAGMA user_version = 10;",
        )?;
    }

    if current < 11 {
        // Whether the filmmaker picked a task's model, or the studio did.
        tx.execute_batch(
            "ALTER TABLE task_routes ADD COLUMN picked INTEGER NOT NULL DEFAULT 0;
             PRAGMA user_version = 11;",
        )?;
    }

    if current < 12 {
        // Blocking. A scene has a set (where its fixed things are); a shot
        // has where the camera and each person stand in it and what each
        // looks at.
        tx.execute_batch(
            "ALTER TABLE scenes ADD COLUMN staging TEXT NOT NULL DEFAULT '';
             ALTER TABLE shots ADD COLUMN blocking_json TEXT NOT NULL DEFAULT '';
             PRAGMA user_version = 12;",
        )?;
    }

    tx.commit()?;
    Ok(())
}

/// First-run path the user chose: `cloud` (future ReelMogul Cloud), `keys`
/// (own API keys), `local` (Ollama / local servers), `mixed`, or the legacy
/// values kept for older studios (`demo`, `none`, `gemini`, `google`,
/// `openai_compat`).
fn is_known_ai_mode(v: &str) -> bool {
    matches!(
        v,
        "cloud"
            | "keys"
            | "local"
            | "mixed"
            | "demo"
            | "none"
            | "gemini"
            | "google"
            | "openai_compat"
    )
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn resolve_default_data_dir() -> Result<PathBuf, CoreError> {
    if let Some(override_dir) = non_empty_env(DATA_DIR_ENV) {
        return Ok(PathBuf::from(override_dir));
    }

    #[cfg(target_os = "windows")]
    {
        if let Some(local_app_data) = non_empty_env("LOCALAPPDATA") {
            return Ok(PathBuf::from(local_app_data).join("ReelMogul"));
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(home) = non_empty_env("HOME") {
            return Ok(PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("ReelMogul"));
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(xdg_data) = non_empty_env("XDG_DATA_HOME") {
            return Ok(PathBuf::from(xdg_data).join("reelmogul"));
        }
        if let Some(home) = non_empty_env("HOME") {
            return Ok(PathBuf::from(home).join(".local/share/reelmogul"));
        }
    }

    Err(CoreError::DataDirUnavailable)
}

pub(crate) fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn ping_reports_empty_store() {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path()).expect("open store");
        store.set_demo_providers(true);
        let info = store.ping().expect("ping");

        assert_eq!(info.status, "ok");
        assert_eq!(info.version, crate::version());
        assert_eq!(info.project_count, 0);
        assert_eq!(info.asset_count, 0);
        assert_eq!(info.data_dir, dir.path().display().to_string());
    }

    #[test]
    fn create_and_list_projects_persists_across_reopen() {
        let dir = TempDir::new().expect("temp dir");

        let created = {
            let store = StudioStore::open_in_dir(dir.path()).expect("open store");
            store.set_demo_providers(true);
            let p1 = store
                .create_project_with_description("  Frontier Station  ", "70s orbital mystery")
                .expect("create p1");
            let p2 = store.create_project("Noir Detective").expect("create p2");
            assert_eq!(p1.name, "Frontier Station");
            assert_eq!(p1.description, "70s orbital mystery");
            assert_ne!(p1.id, p2.id);
            vec![p1, p2]
        };

        let reopened = StudioStore::open_in_dir(dir.path()).expect("reopen store");
        reopened.set_demo_providers(true);
        let listed = reopened.list_projects().expect("list");
        assert_eq!(listed, created);

        let info = reopened.ping().expect("ping");
        assert_eq!(info.project_count, 2);
    }

    #[test]
    fn settings_persist_and_validate() {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path()).expect("open store");
        store.set_demo_providers(true);
        let defaults = store.get_settings().expect("defaults");
        assert_eq!(defaults.theme, "dark");
        assert!(!defaults.onboarding_completed);

        // Finishing setup is gated (complete_onboarding), never a plain settings write.
        let refused = store.update_settings(StudioSettings {
            theme: "light".to_string(),
            ai_mode: "keys".to_string(),
            onboarding_completed: true,
        });
        assert!(refused.is_err());
        let updated = store
            .update_settings(StudioSettings {
                theme: "light".to_string(),
                ai_mode: "gemini".to_string(),
                onboarding_completed: false,
            })
            .expect("update settings");
        assert_eq!(updated.theme, "light");

        let reopened = StudioStore::open_in_dir(dir.path()).expect("reopen");
        reopened.set_demo_providers(true);
        assert_eq!(reopened.get_settings().expect("reload"), updated);

        assert!(
            reopened
                .update_settings(StudioSettings {
                    theme: "neon".to_string(),
                    ..updated
                })
                .is_err()
        );
    }

    #[test]
    fn imports_demo_video_into_cas_with_thumbnail_and_resolves_blob() {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path()).expect("open store");
        store.set_demo_providers(true);
        let proj = store.create_project("Orbital").expect("project");

        let asset = store
            .create_demo_video_asset(Some(&proj.id), "Scene 01 Test", "#f59e0b")
            .expect("create demo video");

        assert_eq!(asset.kind, MediaKind::Video);
        assert_eq!(asset.mime_type, "video/mp4");
        assert_eq!(asset.width, Some(640));
        assert_eq!(asset.height, Some(360));
        assert!(asset.thumbnail_sha256.is_some());
        assert!(store.cas().verify_blob(&asset.blob_sha256).expect("verify"));

        let (blob_path, mime) = store.resolve_blob(&asset.blob_sha256).expect("resolve");
        assert!(blob_path.is_file());
        assert_eq!(mime, "video/mp4");

        let listed = store.list_media_assets(Some(&proj.id)).expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, asset.id);
    }

    #[test]
    fn upgrades_v1_database_cleanly_to_v2() {
        let dir = TempDir::new().expect("temp dir");
        let db_path = dir.path().join("studio.sqlite");
        {
            let conn = Connection::open(&db_path).expect("raw sqlite");
            conn.execute_batch(
                "CREATE TABLE projects (id TEXT PRIMARY KEY, name TEXT NOT NULL, created_at_ms TEXT NOT NULL);
                 INSERT INTO projects (id, name, created_at_ms) VALUES ('p1', 'Legacy Film', '1000');
                 PRAGMA user_version = 1;",
            )
            .expect("seed v1");
        }
        let store = StudioStore::open_in_dir(dir.path()).expect("migrate v1->v2");
        store.set_demo_providers(true);
        let projects = store.list_projects().expect("list");
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].name, "Legacy Film");
        assert_eq!(projects[0].description, "");
    }

    #[test]
    fn rejects_blank_project_name() {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path()).expect("open store");
        store.set_demo_providers(true);
        let err = store
            .create_project("   ")
            .expect_err("blank name should fail");
        assert!(matches!(err, CoreError::InvalidInput(_)));
    }

    #[test]
    fn rejects_future_schema_version() {
        let dir = TempDir::new().expect("temp dir");
        let db_path = dir.path().join("studio.sqlite");
        {
            let conn = Connection::open(&db_path).expect("open raw sqlite");
            conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
                .expect("set future version");
        }
        let err = StudioStore::open_in_dir(dir.path())
            .err()
            .expect("future schema should fail");
        assert!(matches!(
            err,
            CoreError::UnsupportedSchemaVersion {
                found,
                supported
            } if found == SCHEMA_VERSION + 1 && supported == SCHEMA_VERSION
        ));
    }

    #[test]
    fn enables_wal_and_full_sync() {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path()).expect("open store");
        store.set_demo_providers(true);
        let conn = store.conn.lock().expect("lock");
        let journal: String = conn
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .expect("journal_mode");
        let sync: i64 = conn
            .pragma_query_value(None, "synchronous", |row| row.get(0))
            .expect("synchronous");

        assert_eq!(journal.to_lowercase(), "wal");
        assert_eq!(sync, 2); // FULL
    }
}
