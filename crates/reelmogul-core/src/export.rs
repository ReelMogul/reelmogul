// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Self-contained, portable `.rmproject` and `.rmlibrary` ZIP+JSON archive
//! export and offline import with SHA-256 blob verification, strict MIME &
//! relational validation, and archive-bomb / path-traversal defenses.
//! Never exports secrets or API keys.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::cas::validate_sha256;
use crate::casting::CharacterSheet;
use crate::direction::{CreativeDirection, DirectionScope, ProjectBible};
use crate::error::CoreError;
use crate::library::{Collection, ElementLifecycle, ElementRevision, LibraryElement};
use crate::media::MediaKind;
use crate::production::{Scene, Shot, Video};
use crate::project::{MediaAsset, Project};
use crate::storage::{StudioStore, next_id, unix_millis};
use crate::takes::{
    AssemblyConfig, Take, expected_media_kind_for_take, load_assembly, normalize_transition_kind,
};

/// Current portable archive format version.
pub const ARCHIVE_FORMAT_VERSION: u32 = 1;
/// Hard ceiling on entries accepted from an imported archive.
pub const MAX_ARCHIVE_ENTRIES: usize = 2_000;
/// Hard ceiling on total uncompressed bytes read during import (256 MiB).
pub const MAX_ARCHIVE_UNCOMPRESSED_BYTES: u64 = 256 * 1024 * 1024;
/// Hard ceiling on raw compressed archive file size read from disk (256 MiB).
pub const MAX_ARCHIVE_FILE_BYTES: u64 = 256 * 1024 * 1024;
/// Hard ceiling on JSON metadata entry size (16 MiB).
const MAX_JSON_ENTRY_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveManifest {
    pub format_version: u32,
    /// `"rmproject"` or `"rmlibrary"`.
    pub kind: String,
    pub app_version: String,
    pub exported_at_ms: String,
    pub blob_count: u32,
    pub blobs: Vec<ArchiveBlobEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveBlobEntry {
    pub sha256: String,
    pub byte_len: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ElementAssetRecord {
    element_id: String,
    revision_number: u32,
    asset_id: String,
    angle_label: String,
    is_cover: bool,
    sort_order: u32,
    created_at_ms: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProjectBundle {
    project: Project,
    bible: ProjectBible,
    creative_directions: Vec<CreativeDirection>,
    media_assets: Vec<MediaAsset>,
    elements: Vec<LibraryElement>,
    element_revisions: Vec<ElementRevision>,
    element_assets: Vec<ElementAssetRecord>,
    collections: Vec<Collection>,
    videos: Vec<Video>,
    scenes: Vec<Scene>,
    shots: Vec<Shot>,
    takes: Vec<Take>,
    assemblies: Vec<AssemblyConfig>,
    /// Voice casting (Voice element -> provider voice id). Absent in
    /// archives written before schema v7.
    #[serde(default)]
    voice_castings: Vec<VoiceCastingRecord>,
    /// Character element -> cast Voice element.
    #[serde(default)]
    character_voices: Vec<CharacterVoiceRecord>,
    /// Each character's brief and cast state. Casting rounds and auditions
    /// are working history and stay in the studio they were made in.
    #[serde(default)]
    character_sheets: Vec<CharacterSheet>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct VoiceCastingRecord {
    voice_element_id: String,
    provider_id: String,
    /// Absent in archives written before schema v9 (one voice per service).
    #[serde(default)]
    model_id: String,
    voice_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CharacterVoiceRecord {
    character_element_id: String,
    voice_element_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LibraryBundle {
    media_assets: Vec<MediaAsset>,
    elements: Vec<LibraryElement>,
    element_revisions: Vec<ElementRevision>,
    element_assets: Vec<ElementAssetRecord>,
    collections: Vec<Collection>,
}

/// Summary returned to UI / API callers after importing a `.rmproject` archive.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, specta::Type)]
pub struct ImportProjectResult {
    pub project: Project,
    pub imported_elements: u32,
    pub imported_collections: u32,
    pub imported_videos: u32,
    pub imported_shots: u32,
    pub imported_takes: u32,
    pub imported_blobs: u32,
}

/// Summary returned to UI / API callers after importing a `.rmlibrary` pack.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, specta::Type)]
pub struct ImportLibraryResult {
    pub imported_elements: u32,
    pub imported_collections: u32,
    pub imported_blobs: u32,
}

/// Strict allowlist of safe raster image, video, and audio MIME types accepted on import.
/// Explicitly rejects active web content (`text/html`, `image/svg+xml`, `application/javascript`, etc.)
/// to prevent same-origin stored XSS when served over `/m/{token}/{sha256}`.
fn validate_safe_media_mime(kind: MediaKind, raw_mime: &str) -> Result<&'static str, CoreError> {
    let lower = raw_mime.trim().to_ascii_lowercase();
    let canonical = match (kind, lower.as_str()) {
        (MediaKind::Image, "image/png") => "image/png",
        (MediaKind::Image, "image/jpeg") => "image/jpeg",
        (MediaKind::Image, "image/webp") => "image/webp",
        (MediaKind::Image, "image/gif") => "image/gif",
        (MediaKind::Video, "video/mp4") => "video/mp4",
        (MediaKind::Video, "video/webm") => "video/webm",
        (MediaKind::Video, "video/quicktime") => "video/quicktime",
        (MediaKind::Audio, "audio/wav" | "audio/x-wav") => "audio/wav",
        (MediaKind::Audio, "audio/mpeg") => "audio/mpeg",
        (MediaKind::Audio, "audio/mp4") => "audio/mp4",
        (MediaKind::Audio, "audio/ogg") => "audio/ogg",
        (MediaKind::Audio, "audio/flac") => "audio/flac",
        (MediaKind::Audio, "audio/webm") => "audio/webm",
        _ => {
            return Err(CoreError::InvalidInput(format!(
                "disallowed or mismatched media MIME type '{}' for kind '{}'",
                raw_mime,
                kind.as_str()
            )));
        }
    };
    Ok(canonical)
}

fn validate_collection_item_type(raw: &str) -> Result<&'static str, CoreError> {
    match raw {
        "asset" => Ok("asset"),
        "element" => Ok("element"),
        other => Err(CoreError::InvalidInput(format!(
            "invalid collection item_type '{other}' (expected 'asset' or 'element')"
        ))),
    }
}

struct VerifiedArchivePayload {
    payload_bytes: Vec<u8>,
    /// Verified `(sha256, bytes)` pairs checked BEFORE touching CAS.
    verified_blobs: HashMap<String, Vec<u8>>,
}

impl StudioStore {
    /// Exports a Project and its full closure of media blobs, locked Library elements,
    /// Collections, Creative Direction, Bible, Videos, Scenes, Shots, Takes, and Assemblies
    /// as a self-contained `.rmproject` ZIP archive in memory. Strictly read-only; never includes secrets.
    pub fn export_rmproject_bytes(&self, project_id: &str) -> Result<Vec<u8>, CoreError> {
        let project = self
            .list_projects()?
            .into_iter()
            .find(|p| p.id == project_id)
            .ok_or_else(|| CoreError::NotFound(format!("project {project_id}")))?;

        let bible = self.get_project_bible(project_id)?;
        let elements = self.list_library_elements(Some(project_id), true, None)?;
        let collections = self.list_collections(Some(project_id), true)?;
        let videos = self.list_videos(project_id)?;

        let mut scenes = Vec::new();
        let mut shots = Vec::new();
        let mut takes = Vec::new();
        for v in &videos {
            let detail = self.get_video_detail(&v.id)?;
            scenes.extend(detail.scenes);
            shots.extend(detail.shots);
            takes.extend(self.list_video_takes(&v.id)?);
        }

        let (assemblies, creative_directions, element_revisions, element_assets, media_assets) = {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;

            // Read existing assembly rows strictly read-only (never mutate DB during export!)
            let mut assemblies = Vec::new();
            for v in &videos {
                let exists: bool = conn
                    .query_row(
                        "SELECT 1 FROM assemblies WHERE video_id = ?1",
                        params![v.id],
                        |_| Ok(true),
                    )
                    .optional()?
                    .unwrap_or(false);
                if exists {
                    assemblies.push(load_assembly(&conn, &v.id)?);
                }
            }

            let dirs = load_all_project_directions(&conn, project_id)?;
            let elem_ids: Vec<String> = elements.iter().map(|e| e.id.clone()).collect();
            let (revs, eassets) = load_element_revs_and_assets(&conn, &elem_ids)?;

            let mut asset_ids: BTreeSet<String> = BTreeSet::new();
            if let Some(ref cid) = project.cover_asset_id {
                asset_ids.insert(cid.clone());
            }
            let mut stmt = conn.prepare("SELECT id FROM media_assets WHERE project_id = ?1")?;
            for row in stmt.query_map(params![project_id], |r| r.get::<_, String>(0))? {
                asset_ids.insert(row?);
            }
            for ea in &eassets {
                asset_ids.insert(ea.asset_id.clone());
            }
            for c in &collections {
                for item in &c.items {
                    if item.item_type == "asset" {
                        asset_ids.insert(item.item_id.clone());
                    }
                }
            }
            for v in &videos {
                if let Some(ref aid) = v.animatic_asset_id {
                    asset_ids.insert(aid.clone());
                }
            }
            for sh in &shots {
                if let Some(ref aid) = sh.still_asset_id {
                    asset_ids.insert(aid.clone());
                }
            }
            for t in &takes {
                asset_ids.insert(t.asset_id.clone());
            }
            for a in &assemblies {
                if let Some(ref aid) = a.music_asset_id {
                    asset_ids.insert(aid.clone());
                }
                if let Some(ref aid) = a.sfx_asset_id {
                    asset_ids.insert(aid.clone());
                }
                if let Some(ref aid) = a.master_asset_id {
                    asset_ids.insert(aid.clone());
                }
            }

            let assets = load_media_assets_by_ids(&conn, &asset_ids)?;
            (assemblies, dirs, revs, eassets, assets)
        };

        let (voice_castings, character_voices) = {
            let ids: HashSet<&str> = elements.iter().map(|e| e.id.as_str()).collect();
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            let mut stmt = conn.prepare(
                "SELECT voice_element_id, provider_id, model_id, voice_id FROM voice_castings",
            )?;
            let castings: Vec<VoiceCastingRecord> = stmt
                .query_map([], |r| {
                    Ok(VoiceCastingRecord {
                        voice_element_id: r.get(0)?,
                        provider_id: r.get(1)?,
                        model_id: r.get(2)?,
                        voice_id: r.get(3)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .filter(|c| ids.contains(c.voice_element_id.as_str()))
                .collect();
            let mut stmt = conn
                .prepare("SELECT character_element_id, voice_element_id FROM character_voices")?;
            let cast: Vec<CharacterVoiceRecord> = stmt
                .query_map([], |r| {
                    Ok(CharacterVoiceRecord {
                        character_element_id: r.get(0)?,
                        voice_element_id: r.get(1)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .filter(|c| {
                    ids.contains(c.character_element_id.as_str())
                        && ids.contains(c.voice_element_id.as_str())
                })
                .collect();
            (castings, cast)
        };
        let character_sheets = elements
            .iter()
            .filter(|e| e.kind == crate::library::ElementKind::Character)
            .map(|e| self.character_sheet(&e.id))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|s| !s.updated_at_ms.is_empty())
            .collect();
        let bundle = ProjectBundle {
            character_sheets,
            voice_castings,
            character_voices,
            project,
            bible,
            creative_directions,
            media_assets,
            elements,
            element_revisions,
            element_assets,
            collections,
            videos,
            scenes,
            shots,
            takes,
            assemblies,
        };

        self.write_zip_bundle("rmproject", "project.json", &bundle, &bundle.media_assets)
    }

    /// Exports a `.rmproject` archive directly to a filesystem path.
    pub fn export_rmproject(
        &self,
        project_id: &str,
        dst_path: impl AsRef<Path>,
    ) -> Result<usize, CoreError> {
        let bytes = self.export_rmproject_bytes(project_id)?;
        fs::write(dst_path.as_ref(), &bytes)?;
        Ok(bytes.len())
    }

    /// Exports selected Library elements and collections as a portable `.rmlibrary` pack.
    /// If both slices are empty, exports all Global Library elements and collections.
    pub fn export_rmlibrary_bytes(
        &self,
        element_ids: &[String],
        collection_ids: &[String],
    ) -> Result<Vec<u8>, CoreError> {
        let all_elements = self.list_library_elements(None, true, None)?;
        let all_collections = self.list_collections(None, true)?;

        let export_all = element_ids.is_empty() && collection_ids.is_empty();
        let collections: Vec<Collection> = if export_all {
            all_collections
        } else {
            all_collections
                .into_iter()
                .filter(|c| collection_ids.contains(&c.id))
                .collect()
        };

        let mut wanted_elem_ids: BTreeSet<String> = element_ids.iter().cloned().collect();
        for c in &collections {
            for item in &c.items {
                if item.item_type == "element" {
                    wanted_elem_ids.insert(item.item_id.clone());
                }
            }
        }
        let elements: Vec<LibraryElement> = if export_all {
            all_elements
        } else {
            all_elements
                .into_iter()
                .filter(|e| wanted_elem_ids.contains(&e.id))
                .collect()
        };

        let (element_revisions, element_assets, media_assets) = {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            let elem_ids: Vec<String> = elements.iter().map(|e| e.id.clone()).collect();
            let (revs, eassets) = load_element_revs_and_assets(&conn, &elem_ids)?;
            let mut asset_ids: BTreeSet<String> = BTreeSet::new();
            for ea in &eassets {
                asset_ids.insert(ea.asset_id.clone());
            }
            for c in &collections {
                for item in &c.items {
                    if item.item_type == "asset" {
                        asset_ids.insert(item.item_id.clone());
                    }
                }
            }
            let assets = load_media_assets_by_ids(&conn, &asset_ids)?;
            (revs, eassets, assets)
        };

        let bundle = LibraryBundle {
            media_assets,
            elements,
            element_revisions,
            element_assets,
            collections,
        };

        self.write_zip_bundle("rmlibrary", "library.json", &bundle, &bundle.media_assets)
    }

    /// Exports a `.rmlibrary` archive directly to a filesystem path.
    pub fn export_rmlibrary(
        &self,
        element_ids: &[String],
        collection_ids: &[String],
        dst_path: impl AsRef<Path>,
    ) -> Result<usize, CoreError> {
        let bytes = self.export_rmlibrary_bytes(element_ids, collection_ids)?;
        fs::write(dst_path.as_ref(), &bytes)?;
        Ok(bytes.len())
    }

    /// Imports a `.rmproject` ZIP archive from raw bytes into this `StudioStore`,
    /// verifying archive safety, MIME allowlist, relational invariants, and SHA-256
    /// integrity BEFORE writing anything to CAS or SQLite.
    pub fn import_rmproject_bytes(&self, bytes: &[u8]) -> Result<ImportProjectResult, CoreError> {
        let verified = self.parse_and_verify_zip(bytes, "rmproject")?;
        let bundle: ProjectBundle = serde_json::from_slice(&verified.payload_bytes)?;

        // --- Pre-commit validation of EVERY untrusted field BEFORE touching CAS or SQLite ---
        let proj_name = bundle.project.name.trim();
        if proj_name.is_empty() {
            return Err(CoreError::InvalidInput(
                "archive project name must not be empty".to_string(),
            ));
        }

        let mut asset_kinds: HashMap<&str, MediaKind> = HashMap::new();
        let mut validated_mimes: HashMap<&str, &'static str> = HashMap::new();
        for ma in &bundle.media_assets {
            let safe_mime = validate_safe_media_mime(ma.kind, &ma.mime_type)?;
            validate_sha256(&ma.blob_sha256)?;
            if !verified.verified_blobs.contains_key(&ma.blob_sha256)
                && !self.cas.blob_path(&ma.blob_sha256)?.is_file()
            {
                return Err(CoreError::InvalidInput(format!(
                    "archive missing required media blob {}",
                    ma.blob_sha256
                )));
            }
            if let Some(ref thumb) = ma.thumbnail_sha256 {
                validate_sha256(thumb)?;
                if !verified.verified_blobs.contains_key(thumb)
                    && !self.cas.blob_path(thumb)?.is_file()
                {
                    return Err(CoreError::InvalidInput(format!(
                        "archive missing required thumbnail blob {thumb}"
                    )));
                }
            }
            asset_kinds.insert(ma.id.as_str(), ma.kind);
            validated_mimes.insert(ma.id.as_str(), safe_mime);
        }

        for c in &bundle.collections {
            for item in &c.items {
                validate_collection_item_type(&item.item_type)?;
            }
        }
        for t in &bundle.takes {
            let expected_kind = expected_media_kind_for_take(&t.modality)?;
            if let Some(&actual_kind) = asset_kinds.get(t.asset_id.as_str())
                && actual_kind != expected_kind
            {
                return Err(CoreError::InvalidInput(format!(
                    "take {} modality '{}' mismatches asset kind '{}'",
                    t.id,
                    t.modality,
                    actual_kind.as_str()
                )));
            }
        }
        for a in &bundle.assemblies {
            normalize_transition_kind(&a.transition_kind)?;
            if !a.dialogue_gain_db.is_finite()
                || !a.music_gain_db.is_finite()
                || !a.sfx_gain_db.is_finite()
            {
                return Err(CoreError::InvalidInput(
                    "archive assembly gains must be finite".to_string(),
                ));
            }
        }

        // All validation passed! Now ingest verified blobs into CAS (zero pollution on error!)
        let mut blob_sizes: HashMap<String, u64> = HashMap::new();
        for (sha, data) in &verified.verified_blobs {
            let stored = self.cas.ingest_bytes(data)?;
            if &stored.sha256 != sha {
                return Err(CoreError::InvalidInput(format!(
                    "CAS hash verification mismatch for {sha}"
                )));
            }
            blob_sizes.insert(sha.clone(), stored.byte_size);
        }
        let imported_blobs = u32::try_from(verified.verified_blobs.len()).unwrap_or(0);

        let now_ms = unix_millis();
        let now_str = now_ms.to_string();
        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let new_project_id = next_id(&tx, "proj", now_ms)?;
        tx.execute(
            "INSERT INTO projects (id, name, description, cover_asset_id, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, NULL, ?4, ?4)",
            params![
                new_project_id,
                proj_name,
                bundle.project.description.trim(),
                now_str,
            ],
        )?;

        // 1. Media assets (remapped IDs, verified byte_size from CAS, allowlisted MIME)
        let mut asset_map: HashMap<String, String> = HashMap::new();
        for ma in &bundle.media_assets {
            let new_aid = next_id(&tx, "asset", now_ms)?;
            let safe_mime = validated_mimes[ma.id.as_str()];
            let actual_size = match blob_sizes.get(&ma.blob_sha256) {
                Some(&sz) => sz,
                None => fs::metadata(self.cas.blob_path(&ma.blob_sha256)?)?.len(),
            };
            tx.execute(
                "INSERT INTO media_assets (
                    id, project_id, kind, filename, mime_type, byte_size, blob_sha256,
                    thumbnail_sha256, width, height, duration_ms, source, provenance_json, created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, '{}', ?13)",
                params![
                    new_aid,
                    new_project_id,
                    ma.kind.as_str(),
                    ma.filename,
                    safe_mime,
                    i64::try_from(actual_size).unwrap_or(i64::MAX),
                    ma.blob_sha256,
                    ma.thumbnail_sha256,
                    ma.width.map(i64::from),
                    ma.height.map(i64::from),
                    ma.duration_ms.map(i64::from),
                    ma.source,
                    ma.created_at_ms,
                ],
            )?;
            asset_map.insert(ma.id.clone(), new_aid);
        }

        let mapped_cover = bundle
            .project
            .cover_asset_id
            .as_ref()
            .and_then(|old| asset_map.get(old))
            .cloned();
        if let Some(ref cid) = mapped_cover {
            tx.execute(
                "UPDATE projects SET cover_asset_id = ?2 WHERE id = ?1",
                params![new_project_id, cid],
            )?;
        }

        // 2. Project Bible
        tx.execute(
            "INSERT INTO project_bibles (
                project_id, logline, world_rules, character_relationships,
                continuity_notes, episode_arc, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                new_project_id,
                bundle.bible.logline,
                bundle.bible.world_rules,
                bundle.bible.character_relationships,
                bundle.bible.continuity_notes,
                bundle.bible.episode_arc,
                now_str,
            ],
        )?;

        // 3. Elements, Revisions (deduped), Element Assets
        let mut elem_map: HashMap<String, String> = HashMap::new();
        for el in &bundle.elements {
            let new_eid = next_id(&tx, "elem", now_ms)?;
            tx.execute(
                "INSERT INTO library_elements (
                    id, scope, project_id, kind, name, description, prompt_notes,
                    current_revision, lifecycle, created_at_ms, updated_at_ms
                 ) VALUES (?1, 'project', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    new_eid,
                    new_project_id,
                    el.kind.as_str(),
                    el.name,
                    el.description,
                    el.prompt_notes,
                    i64::from(el.current_revision.max(1)),
                    el.lifecycle.as_str(),
                    el.created_at_ms,
                    el.updated_at_ms,
                ],
            )?;
            elem_map.insert(el.id.clone(), new_eid);
        }

        for rev in &bundle.element_revisions {
            if let Some(new_eid) = elem_map.get(&rev.element_id) {
                let new_rid = next_id(&tx, "erev", now_ms)?;
                tx.execute(
                    "INSERT OR IGNORE INTO element_revisions (
                        id, element_id, revision_number, lifecycle, name, description, prompt_notes, created_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        new_rid,
                        new_eid,
                        i64::from(rev.revision_number.max(1)),
                        rev.lifecycle.as_str(),
                        rev.name,
                        rev.description,
                        rev.prompt_notes,
                        rev.created_at_ms,
                    ],
                )?;
            }
        }

        for ea in &bundle.element_assets {
            if let (Some(new_eid), Some(new_aid)) =
                (elem_map.get(&ea.element_id), asset_map.get(&ea.asset_id))
            {
                let new_eaid = next_id(&tx, "easset", now_ms)?;
                tx.execute(
                    "INSERT INTO element_assets (
                        id, element_id, revision_number, asset_id, angle_label, is_cover, sort_order, created_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        new_eaid,
                        new_eid,
                        i64::from(ea.revision_number.max(1)),
                        new_aid,
                        ea.angle_label,
                        i64::from(ea.is_cover),
                        i64::from(ea.sort_order),
                        ea.created_at_ms,
                    ],
                )?;
            }
        }

        // Voice casting, remapped onto the imported elements.
        for vc in &bundle.voice_castings {
            if let Some(new_vid) = elem_map.get(&vc.voice_element_id)
                && crate::ai::canonical_provider_id(&vc.provider_id).is_ok()
                && !vc.voice_id.trim().is_empty()
                && vc.voice_id.len() <= 128
                && vc.model_id.len() <= 200
            {
                tx.execute(
                    "INSERT OR REPLACE INTO voice_castings (voice_element_id, provider_id, model_id, voice_id)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![
                        new_vid,
                        vc.provider_id,
                        vc.model_id.trim(),
                        vc.voice_id.trim()
                    ],
                )?;
            }
        }
        for cv in &bundle.character_voices {
            if let (Some(new_cid), Some(new_vid)) = (
                elem_map.get(&cv.character_element_id),
                elem_map.get(&cv.voice_element_id),
            ) {
                tx.execute(
                    "INSERT OR REPLACE INTO character_voices (character_element_id, voice_element_id)
                     VALUES (?1, ?2)",
                    params![new_cid, new_vid],
                )?;
            }
        }

        for sheet in &bundle.character_sheets {
            if let Some(new_id) = elem_map.get(&sheet.element_id) {
                tx.execute(
                    "INSERT OR REPLACE INTO character_sheets
                         (element_id, traits_json, cast_state, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![
                        new_id,
                        serde_json::to_string(&sheet.traits.clamped())?,
                        sheet.cast_state.as_str(),
                        now_ms.to_string()
                    ],
                )?;
            }
        }

        // 4. Collections
        let mut coll_map: HashMap<String, String> = HashMap::new();
        for c in &bundle.collections {
            let new_cid = next_id(&tx, "coll", now_ms)?;
            tx.execute(
                "INSERT INTO collections (id, scope, project_id, name, description, created_at_ms, updated_at_ms)
                 VALUES (?1, 'project', ?2, ?3, ?4, ?5, ?6)",
                params![
                    new_cid,
                    new_project_id,
                    c.name,
                    c.description,
                    c.created_at_ms,
                    c.updated_at_ms,
                ],
            )?;
            for item in &c.items {
                let item_type = validate_collection_item_type(&item.item_type)?;
                let mapped_item = if item_type == "element" {
                    elem_map.get(&item.item_id)
                } else {
                    asset_map.get(&item.item_id)
                };
                if let Some(new_target) = mapped_item {
                    let new_ci = next_id(&tx, "citem", now_ms)?;
                    tx.execute(
                        "INSERT OR IGNORE INTO collection_items (id, collection_id, item_type, item_id, sort_order, created_at_ms)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![
                            new_ci,
                            new_cid,
                            item_type,
                            new_target,
                            i64::from(item.sort_order),
                            now_str,
                        ],
                    )?;
                }
            }
            coll_map.insert(c.id.clone(), new_cid);
        }

        // 5. Videos, Scenes, Shots, Takes, Assemblies (with strict parent consistency & single-winner take enforcement)
        let mut video_map: HashMap<String, String> = HashMap::new();
        for v in &bundle.videos {
            let new_vid = next_id(&tx, "vid", now_ms)?;
            let anim_id = v
                .animatic_asset_id
                .as_ref()
                .and_then(|old| asset_map.get(old))
                .cloned();
            let safe_fps_num = v.fps_num.clamp(1, 60);
            let safe_fps_den = v.fps_den.clamp(1, 1001);
            let safe_w = (v.width.clamp(160, 3840) / 2) * 2;
            let safe_h = (v.height.clamp(90, 2160) / 2) * 2;
            tx.execute(
                "INSERT INTO videos (
                    id, project_id, title, episode_number, synopsis, script_text,
                    fps_num, fps_den, width, height, animatic_asset_id, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    new_vid,
                    new_project_id,
                    v.title,
                    i64::from(v.episode_number.max(1)),
                    v.synopsis,
                    v.script_text,
                    i64::from(safe_fps_num),
                    i64::from(safe_fps_den),
                    i64::from(safe_w),
                    i64::from(safe_h),
                    anim_id,
                    v.created_at_ms,
                    v.updated_at_ms,
                ],
            )?;
            video_map.insert(v.id.clone(), new_vid);
        }

        let mut scene_map: HashMap<String, (String, String)> = HashMap::new();
        for sc in &bundle.scenes {
            if let Some(new_vid) = video_map.get(&sc.video_id) {
                let new_scid = next_id(&tx, "scn", now_ms)?;
                tx.execute(
                    "INSERT INTO scenes (
                        id, video_id, scene_number, heading, location_name, time_of_day, summary, created_at_ms, updated_at_ms, staging
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, ?9)",
                    params![
                        new_scid,
                        new_vid,
                        i64::from(sc.scene_number.max(1)),
                        sc.heading,
                        sc.location_name,
                        sc.time_of_day,
                        sc.summary,
                        now_str,
                        crate::blocking::clean_text(
                            &sc.staging,
                            crate::blocking::MAX_STAGING_CHARS
                        ),
                    ],
                )?;
                scene_map.insert(sc.id.clone(), (new_scid, new_vid.clone()));
            }
        }

        let mut shot_map: HashMap<String, (String, String)> = HashMap::new();
        for sh in &bundle.shots {
            if let (Some(new_vid), Some((new_scid, scene_vid))) =
                (video_map.get(&sh.video_id), scene_map.get(&sh.scene_id))
            {
                if new_vid != scene_vid {
                    return Err(CoreError::InvalidInput(format!(
                        "shot {} references scene {} in a different video",
                        sh.id, sh.scene_id
                    )));
                }
                let new_shid = next_id(&tx, "shot", now_ms)?;
                let still_id = sh
                    .still_asset_id
                    .as_ref()
                    .and_then(|old| asset_map.get(old))
                    .cloned();
                let mapped_elems: Vec<String> = sh
                    .linked_element_ids
                    .iter()
                    .filter_map(|old| elem_map.get(old).cloned())
                    .collect();
                let mapped_colls: Vec<String> = sh
                    .linked_collection_ids
                    .iter()
                    .filter_map(|old| coll_map.get(old).cloned())
                    .collect();
                tx.execute(
                    "INSERT INTO shots (
                        id, scene_id, video_id, shot_number, title, description,
                        dialogue_speaker, dialogue_line, framing, camera_movement,
                        lens_mm, lighting_note, duration_ms, still_asset_id,
                        linked_element_ids_json, linked_collection_ids_json,
                        is_stale, stale_reason, created_at_ms, updated_at_ms, sync_strategy,
                        delivery, plan_source, blocking_json
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?19, ?20, ?21, ?22, ?23)",
                    params![
                        new_shid,
                        new_scid,
                        new_vid,
                        i64::from(sh.shot_number.max(1)),
                        sh.title,
                        sh.description,
                        sh.dialogue_speaker,
                        sh.dialogue_line,
                        sh.framing,
                        sh.camera_movement,
                        i64::from(sh.lens_mm.clamp(12, 200)),
                        sh.lighting_note,
                        i64::from(sh.duration_ms.clamp(200, 60_000)),
                        still_id,
                        serde_json::to_string(&mapped_elems)?,
                        serde_json::to_string(&mapped_colls)?,
                        i64::from(sh.is_stale),
                        sh.stale_reason,
                        sh.updated_at_ms,
                        match sh.sync_strategy.as_str() {
                            s @ ("joint" | "split") => s,
                            _ => "auto",
                        },
                        sh.delivery.chars().take(200).collect::<String>(),
                        match sh.plan_source.as_str() {
                            s @ ("scene_plan" | "manual") => s,
                            _ => "parser",
                        },
                        sh.blocking.cleaned().to_column(),
                    ],
                )?;
                shot_map.insert(sh.id.clone(), (new_shid, new_vid.clone()));
            }
        }

        let mut imported_takes: u32 = 0;
        let mut selected_winners: HashSet<(String, String)> = HashSet::new();
        for t in &bundle.takes {
            if let (Some(new_vid), Some((new_shid, shot_vid)), Some(new_aid)) = (
                video_map.get(&t.video_id),
                shot_map.get(&t.shot_id),
                asset_map.get(&t.asset_id),
            ) {
                if new_vid != shot_vid {
                    return Err(CoreError::InvalidInput(format!(
                        "take {} references shot {} in a different video",
                        t.id, t.shot_id
                    )));
                }
                let new_tid = next_id(&tx, "take", now_ms)?;
                let safe_dur = t.duration_ms.clamp(200, 60_000);
                let safe_in = t.trim_in_ms.min(safe_dur.saturating_sub(200));
                let safe_out = t
                    .trim_out_ms
                    .map(|o| o.clamp(safe_in.saturating_add(200), safe_dur));
                // Enforce single-winner invariant per (shot_id, modality)
                let will_select = t.is_selected
                    && selected_winners.insert((new_shid.clone(), t.modality.clone()));
                tx.execute(
                    "INSERT INTO takes (
                        id, shot_id, video_id, modality, take_number, asset_id, job_id,
                        is_selected, is_stale, stale_reason, duration_ms, trim_in_ms,
                        trim_out_ms, notes, created_at_ms, has_audio, audio_role, use_take_audio
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
                    params![
                        new_tid,
                        new_shid,
                        new_vid,
                        t.modality,
                        i64::from(t.take_number.max(1)),
                        new_aid,
                        i64::from(will_select),
                        i64::from(t.is_stale),
                        t.stale_reason,
                        i64::from(safe_dur),
                        i64::from(safe_in),
                        safe_out.map(i64::from),
                        t.notes,
                        t.created_at_ms,
                        i64::from(t.has_audio),
                        match t.audio_role.as_str() {
                            r @ ("ambient" | "dialogue") => r,
                            _ => "none",
                        },
                        i64::from(t.use_take_audio),
                    ],
                )?;
                imported_takes += 1;
            }
        }

        let mut seen_asm_videos: HashSet<String> = HashSet::new();
        for a in &bundle.assemblies {
            if let Some(new_vid) = video_map.get(&a.video_id)
                && seen_asm_videos.insert(new_vid.clone())
            {
                let new_asmid = next_id(&tx, "asm", now_ms)?;
                let trans = normalize_transition_kind(&a.transition_kind)?;
                let music_id = a
                    .music_asset_id
                    .as_ref()
                    .and_then(|old| asset_map.get(old))
                    .cloned();
                let sfx_id = a
                    .sfx_asset_id
                    .as_ref()
                    .and_then(|old| asset_map.get(old))
                    .cloned();
                let master_id = a
                    .master_asset_id
                    .as_ref()
                    .and_then(|old| asset_map.get(old))
                    .cloned();
                tx.execute(
                    "INSERT INTO assemblies (
                        id, video_id, transition_kind, transition_ms,
                        dialogue_gain_db, music_gain_db, sfx_gain_db,
                        music_asset_id, sfx_asset_id, master_asset_id,
                        is_stale, stale_reason, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                    params![
                        new_asmid,
                        new_vid,
                        trans,
                        i64::from(a.transition_ms.clamp(100, 1500)),
                        a.dialogue_gain_db.clamp(-40.0, 12.0),
                        a.music_gain_db.clamp(-40.0, 12.0),
                        a.sfx_gain_db.clamp(-40.0, 12.0),
                        music_id,
                        sfx_id,
                        master_id,
                        i64::from(a.is_stale),
                        a.stale_reason,
                        a.updated_at_ms,
                    ],
                )?;
            }
        }

        // 6. Creative Directions
        for cd in &bundle.creative_directions {
            let mapped_scope = match cd.scope_kind {
                DirectionScope::Project => Some(new_project_id.clone()),
                DirectionScope::Video => video_map.get(&cd.scope_id).cloned(),
                DirectionScope::Scene => scene_map.get(&cd.scope_id).map(|(id, _)| id.clone()),
                DirectionScope::Shot => shot_map.get(&cd.scope_id).map(|(id, _)| id.clone()),
            };
            if let Some(new_scope_id) = mapped_scope {
                let new_cdid = next_id(&tx, "cdir", now_ms)?;
                tx.execute(
                    "INSERT OR IGNORE INTO creative_directions (
                        id, project_id, scope_kind, scope_id, preset_id,
                        visual_style, lighting, color_palette, camera_grammar,
                        lens_language, pacing, audio_mood, negative_prompt, revision, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                    params![
                        new_cdid,
                        new_project_id,
                        cd.scope_kind.as_str(),
                        new_scope_id,
                        cd.preset_id,
                        cd.visual_style,
                        cd.lighting,
                        cd.color_palette,
                        cd.camera_grammar,
                        cd.lens_language,
                        cd.pacing,
                        cd.audio_mood,
                        cd.negative_prompt,
                        i64::from(cd.revision.max(1)),
                        cd.updated_at_ms,
                    ],
                )?;
            }
        }

        tx.commit()?;

        let imported_project = Project {
            id: new_project_id,
            name: proj_name.to_string(),
            description: bundle.project.description.trim().to_string(),
            cover_asset_id: mapped_cover,
            created_at_ms: now_str,
        };

        Ok(ImportProjectResult {
            project: imported_project,
            imported_elements: u32::try_from(elem_map.len()).unwrap_or(0),
            imported_collections: u32::try_from(coll_map.len()).unwrap_or(0),
            imported_videos: u32::try_from(video_map.len()).unwrap_or(0),
            imported_shots: u32::try_from(shot_map.len()).unwrap_or(0),
            imported_takes,
            imported_blobs,
        })
    }

    /// Imports a `.rmproject` archive from a filesystem path (capped at `MAX_ARCHIVE_FILE_BYTES`).
    pub fn import_rmproject(
        &self,
        src_path: impl AsRef<Path>,
    ) -> Result<ImportProjectResult, CoreError> {
        let meta = fs::metadata(src_path.as_ref())?;
        if meta.len() > MAX_ARCHIVE_FILE_BYTES {
            return Err(CoreError::InvalidInput(format!(
                "archive file exceeds maximum allowed size ({MAX_ARCHIVE_FILE_BYTES} bytes)"
            )));
        }
        let bytes = fs::read(src_path.as_ref())?;
        self.import_rmproject_bytes(&bytes)
    }

    /// Imports a `.rmlibrary` pack into the Global Library with SHA-256 & MIME verification.
    pub fn import_rmlibrary_bytes(&self, bytes: &[u8]) -> Result<ImportLibraryResult, CoreError> {
        let verified = self.parse_and_verify_zip(bytes, "rmlibrary")?;
        let bundle: LibraryBundle = serde_json::from_slice(&verified.payload_bytes)?;

        // Validate every asset (including thumbnail_sha256 & safe MIME) BEFORE touching CAS or SQLite
        let mut validated_mimes: HashMap<&str, &'static str> = HashMap::new();
        for ma in &bundle.media_assets {
            let safe_mime = validate_safe_media_mime(ma.kind, &ma.mime_type)?;
            validate_sha256(&ma.blob_sha256)?;
            if !verified.verified_blobs.contains_key(&ma.blob_sha256)
                && !self.cas.blob_path(&ma.blob_sha256)?.is_file()
            {
                return Err(CoreError::InvalidInput(format!(
                    "library pack missing blob {}",
                    ma.blob_sha256
                )));
            }
            if let Some(ref thumb) = ma.thumbnail_sha256 {
                validate_sha256(thumb)?;
                if !verified.verified_blobs.contains_key(thumb)
                    && !self.cas.blob_path(thumb)?.is_file()
                {
                    return Err(CoreError::InvalidInput(format!(
                        "library pack missing thumbnail blob {thumb}"
                    )));
                }
            }
            validated_mimes.insert(ma.id.as_str(), safe_mime);
        }
        for c in &bundle.collections {
            for item in &c.items {
                validate_collection_item_type(&item.item_type)?;
            }
        }

        // Ingest verified blobs into CAS only after all JSON & hash checks succeeded
        let mut blob_sizes: HashMap<String, u64> = HashMap::new();
        for (sha, data) in &verified.verified_blobs {
            let stored = self.cas.ingest_bytes(data)?;
            if &stored.sha256 != sha {
                return Err(CoreError::InvalidInput(format!(
                    "CAS hash verification mismatch for {sha}"
                )));
            }
            blob_sizes.insert(sha.clone(), stored.byte_size);
        }
        let imported_blobs = u32::try_from(verified.verified_blobs.len()).unwrap_or(0);

        let now_ms = unix_millis();
        let now_str = now_ms.to_string();
        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let mut asset_map: HashMap<String, String> = HashMap::new();
        for ma in &bundle.media_assets {
            let new_aid = next_id(&tx, "asset", now_ms)?;
            let safe_mime = validated_mimes[ma.id.as_str()];
            let actual_size = match blob_sizes.get(&ma.blob_sha256) {
                Some(&sz) => sz,
                None => fs::metadata(self.cas.blob_path(&ma.blob_sha256)?)?.len(),
            };
            tx.execute(
                "INSERT INTO media_assets (
                    id, project_id, kind, filename, mime_type, byte_size, blob_sha256,
                    thumbnail_sha256, width, height, duration_ms, source, provenance_json, created_at_ms
                 ) VALUES (?1, NULL, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, '{}', ?12)",
                params![
                    new_aid,
                    ma.kind.as_str(),
                    ma.filename,
                    safe_mime,
                    i64::try_from(actual_size).unwrap_or(i64::MAX),
                    ma.blob_sha256,
                    ma.thumbnail_sha256,
                    ma.width.map(i64::from),
                    ma.height.map(i64::from),
                    ma.duration_ms.map(i64::from),
                    ma.source,
                    ma.created_at_ms,
                ],
            )?;
            asset_map.insert(ma.id.clone(), new_aid);
        }

        let mut elem_map: HashMap<String, String> = HashMap::new();
        for el in &bundle.elements {
            let new_eid = next_id(&tx, "elem", now_ms)?;
            tx.execute(
                "INSERT INTO library_elements (
                    id, scope, project_id, kind, name, description, prompt_notes,
                    current_revision, lifecycle, created_at_ms, updated_at_ms
                 ) VALUES (?1, 'global', NULL, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    new_eid,
                    el.kind.as_str(),
                    el.name,
                    el.description,
                    el.prompt_notes,
                    i64::from(el.current_revision.max(1)),
                    el.lifecycle.as_str(),
                    el.created_at_ms,
                    el.updated_at_ms,
                ],
            )?;
            elem_map.insert(el.id.clone(), new_eid);
        }

        for rev in &bundle.element_revisions {
            if let Some(new_eid) = elem_map.get(&rev.element_id) {
                let new_rid = next_id(&tx, "erev", now_ms)?;
                tx.execute(
                    "INSERT OR IGNORE INTO element_revisions (
                        id, element_id, revision_number, lifecycle, name, description, prompt_notes, created_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        new_rid,
                        new_eid,
                        i64::from(rev.revision_number.max(1)),
                        rev.lifecycle.as_str(),
                        rev.name,
                        rev.description,
                        rev.prompt_notes,
                        rev.created_at_ms,
                    ],
                )?;
            }
        }

        for ea in &bundle.element_assets {
            if let (Some(new_eid), Some(new_aid)) =
                (elem_map.get(&ea.element_id), asset_map.get(&ea.asset_id))
            {
                let new_eaid = next_id(&tx, "easset", now_ms)?;
                tx.execute(
                    "INSERT INTO element_assets (
                        id, element_id, revision_number, asset_id, angle_label, is_cover, sort_order, created_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        new_eaid,
                        new_eid,
                        i64::from(ea.revision_number.max(1)),
                        new_aid,
                        ea.angle_label,
                        i64::from(ea.is_cover),
                        i64::from(ea.sort_order),
                        ea.created_at_ms,
                    ],
                )?;
            }
        }

        let mut imported_colls: u32 = 0;
        for c in &bundle.collections {
            let new_cid = next_id(&tx, "coll", now_ms)?;
            tx.execute(
                "INSERT INTO collections (id, scope, project_id, name, description, created_at_ms, updated_at_ms)
                 VALUES (?1, 'global', NULL, ?2, ?3, ?4, ?5)",
                params![new_cid, c.name, c.description, c.created_at_ms, c.updated_at_ms],
            )?;
            for item in &c.items {
                let item_type = validate_collection_item_type(&item.item_type)?;
                let mapped = if item_type == "element" {
                    elem_map.get(&item.item_id)
                } else {
                    asset_map.get(&item.item_id)
                };
                if let Some(new_target) = mapped {
                    let new_ci = next_id(&tx, "citem", now_ms)?;
                    tx.execute(
                        "INSERT OR IGNORE INTO collection_items (id, collection_id, item_type, item_id, sort_order, created_at_ms)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![
                            new_ci,
                            new_cid,
                            item_type,
                            new_target,
                            i64::from(item.sort_order),
                            now_str,
                        ],
                    )?;
                }
            }
            imported_colls += 1;
        }

        tx.commit()?;

        Ok(ImportLibraryResult {
            imported_elements: u32::try_from(elem_map.len()).unwrap_or(0),
            imported_collections: imported_colls,
            imported_blobs,
        })
    }

    /// Imports a `.rmlibrary` archive from a filesystem path (capped at `MAX_ARCHIVE_FILE_BYTES`).
    pub fn import_rmlibrary(
        &self,
        src_path: impl AsRef<Path>,
    ) -> Result<ImportLibraryResult, CoreError> {
        let meta = fs::metadata(src_path.as_ref())?;
        if meta.len() > MAX_ARCHIVE_FILE_BYTES {
            return Err(CoreError::InvalidInput(format!(
                "archive file exceeds maximum allowed size ({MAX_ARCHIVE_FILE_BYTES} bytes)"
            )));
        }
        let bytes = fs::read(src_path.as_ref())?;
        self.import_rmlibrary_bytes(&bytes)
    }

    fn write_zip_bundle<T: Serialize>(
        &self,
        kind: &str,
        payload_name: &str,
        payload: &T,
        media_assets: &[MediaAsset],
    ) -> Result<Vec<u8>, CoreError> {
        let mut blob_shas: BTreeSet<String> = BTreeSet::new();
        for ma in media_assets {
            blob_shas.insert(ma.blob_sha256.clone());
            if let Some(ref thumb) = ma.thumbnail_sha256 {
                blob_shas.insert(thumb.clone());
            }
        }

        let mut blob_entries: Vec<ArchiveBlobEntry> = Vec::with_capacity(blob_shas.len());
        let mut buf = Cursor::new(Vec::<u8>::new());
        {
            let mut zw = ZipWriter::new(&mut buf);
            let json_opts =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            let blob_opts =
                SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

            for sha in &blob_shas {
                let path = self.cas.blob_path(sha)?;
                let data = fs::read(&path)?;
                blob_entries.push(ArchiveBlobEntry {
                    sha256: sha.clone(),
                    byte_len: data.len() as u64,
                });
                zw.start_file(format!("blobs/{sha}"), blob_opts)
                    .map_err(|e| CoreError::InvalidInput(format!("zip write error: {e}")))?;
                zw.write_all(&data)?;
            }

            let manifest = ArchiveManifest {
                format_version: ARCHIVE_FORMAT_VERSION,
                kind: kind.to_string(),
                app_version: crate::version().to_string(),
                exported_at_ms: unix_millis().to_string(),
                blob_count: u32::try_from(blob_entries.len()).unwrap_or(0),
                blobs: blob_entries,
            };

            let manifest_json = serde_json::to_vec_pretty(&manifest)?;
            zw.start_file("manifest.json", json_opts)
                .map_err(|e| CoreError::InvalidInput(format!("zip write error: {e}")))?;
            zw.write_all(&manifest_json)?;

            let payload_json = serde_json::to_vec_pretty(payload)?;
            zw.start_file(payload_name, json_opts)
                .map_err(|e| CoreError::InvalidInput(format!("zip write error: {e}")))?;
            zw.write_all(&payload_json)?;

            zw.finish()
                .map_err(|e| CoreError::InvalidInput(format!("zip finish error: {e}")))?;
        }
        Ok(buf.into_inner())
    }

    /// Reads, bounds-checks, and SHA-256-verifies a ZIP archive in memory WITHOUT
    /// writing any bytes to the CAS until callers finish validating bundle JSON.
    fn parse_and_verify_zip(
        &self,
        bytes: &[u8],
        expected_kind: &str,
    ) -> Result<VerifiedArchivePayload, CoreError> {
        let mut archive = ZipArchive::new(Cursor::new(bytes))
            .map_err(|e| CoreError::InvalidInput(format!("invalid archive zip: {e}")))?;

        if archive.len() > MAX_ARCHIVE_ENTRIES {
            return Err(CoreError::InvalidInput(format!(
                "archive exceeds maximum entry count ({MAX_ARCHIVE_ENTRIES})"
            )));
        }

        let expected_payload_name = if expected_kind == "rmproject" {
            "project.json"
        } else {
            "library.json"
        };

        let mut seen_names: HashSet<String> = HashSet::new();
        let mut total_read: u64 = 0;
        let mut manifest_bytes: Option<Vec<u8>> = None;
        let mut payload_bytes: Option<Vec<u8>> = None;
        let mut verified_blobs: HashMap<String, Vec<u8>> = HashMap::new();

        for idx in 0..archive.len() {
            let entry = archive
                .by_index(idx)
                .map_err(|e| CoreError::InvalidInput(format!("zip entry error: {e}")))?;

            let name = entry
                .name()
                .map_err(|e| CoreError::InvalidInput(format!("invalid zip entry name: {e}")))?
                .into_owned();
            if name.is_empty()
                || name.starts_with('/')
                || name.contains('\\')
                || name.contains("..")
                || name.contains('\0')
            {
                return Err(CoreError::InvalidInput(format!(
                    "unsafe archive entry path rejected: {name}"
                )));
            }
            if !seen_names.insert(name.clone()) {
                return Err(CoreError::InvalidInput(format!(
                    "duplicate archive entry rejected: {name}"
                )));
            }
            if let Some(mode) = entry.unix_mode() {
                let ftype = mode & 0o170000;
                // Allow unset file type (0), regular file (0o100000), or directory (0o040000);
                // reject symlinks, FIFOs, sockets, and device nodes.
                if ftype != 0 && ftype != 0o100000 && ftype != 0o040000 {
                    return Err(CoreError::InvalidInput(format!(
                        "unsupported special file mode in archive entry: {name}"
                    )));
                }
            }
            if entry.is_dir() {
                if name == "blobs/" {
                    continue;
                }
                return Err(CoreError::InvalidInput(format!(
                    "unexpected directory entry in archive: {name}"
                )));
            }

            let remaining = MAX_ARCHIVE_UNCOMPRESSED_BYTES.saturating_sub(total_read);
            if remaining == 0 {
                return Err(CoreError::InvalidInput(
                    "archive exceeds maximum uncompressed size limit".to_string(),
                ));
            }

            if name == "manifest.json" || name == expected_payload_name {
                let limit = remaining.min(MAX_JSON_ENTRY_BYTES);
                let mut data = Vec::new();
                entry.take(limit + 1).read_to_end(&mut data)?;
                if (data.len() as u64) > limit {
                    return Err(CoreError::InvalidInput(format!(
                        "metadata entry '{name}' exceeds size limit"
                    )));
                }
                total_read = total_read.saturating_add(data.len() as u64);
                if name == "manifest.json" {
                    manifest_bytes = Some(data);
                } else {
                    payload_bytes = Some(data);
                }
            } else if let Some(sha) = name.strip_prefix("blobs/") {
                validate_sha256(sha)?;
                let mut data = Vec::new();
                entry.take(remaining + 1).read_to_end(&mut data)?;
                if (data.len() as u64) > remaining {
                    return Err(CoreError::InvalidInput(
                        "archive exceeds maximum uncompressed size limit".to_string(),
                    ));
                }
                total_read = total_read.saturating_add(data.len() as u64);
                // Verify SHA-256 BEFORE ever touching CAS on disk!
                let computed = hex::encode(Sha256::digest(&data));
                if computed != sha {
                    return Err(CoreError::InvalidInput(format!(
                        "corrupted blob in archive: expected {sha}, computed {computed}"
                    )));
                }
                verified_blobs.insert(sha.to_string(), data);
            } else {
                return Err(CoreError::InvalidInput(format!(
                    "unexpected archive entry '{name}'"
                )));
            }
        }

        let manifest_raw = manifest_bytes
            .ok_or_else(|| CoreError::InvalidInput("archive missing manifest.json".to_string()))?;
        let manifest: ArchiveManifest = serde_json::from_slice(&manifest_raw)?;
        if manifest.format_version != ARCHIVE_FORMAT_VERSION {
            return Err(CoreError::InvalidInput(format!(
                "unsupported archive format_version {} (expected {ARCHIVE_FORMAT_VERSION})",
                manifest.format_version
            )));
        }
        if manifest.kind != expected_kind {
            return Err(CoreError::InvalidInput(format!(
                "archive kind '{}' does not match expected '{expected_kind}'",
                manifest.kind
            )));
        }
        // Cross-check manifest blob entries against verified archive blobs
        for entry in &manifest.blobs {
            validate_sha256(&entry.sha256)?;
            let Some(blob_data) = verified_blobs.get(&entry.sha256) else {
                return Err(CoreError::InvalidInput(format!(
                    "manifest declares missing blob {}",
                    entry.sha256
                )));
            };
            if (blob_data.len() as u64) != entry.byte_len {
                return Err(CoreError::InvalidInput(format!(
                    "manifest byte_len mismatch for blob {}",
                    entry.sha256
                )));
            }
        }

        let payload_raw = payload_bytes.ok_or_else(|| {
            CoreError::InvalidInput(format!("archive missing {expected_payload_name}"))
        })?;

        Ok(VerifiedArchivePayload {
            payload_bytes: payload_raw,
            verified_blobs,
        })
    }
}

fn load_all_project_directions(
    conn: &Connection,
    project_id: &str,
) -> Result<Vec<CreativeDirection>, CoreError> {
    let mut stmt = conn.prepare(
        "SELECT id, project_id, scope_kind, scope_id, preset_id,
                visual_style, lighting, color_palette, camera_grammar,
                lens_language, pacing, audio_mood, negative_prompt, revision, updated_at_ms
         FROM creative_directions WHERE project_id = ?1 ORDER BY rowid ASC",
    )?;
    let rows = stmt.query_map(params![project_id], |r| {
        let scope_str: String = r.get(2)?;
        let rev: i64 = r.get(13)?;
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            scope_str,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, String>(7)?,
            r.get::<_, String>(8)?,
            r.get::<_, String>(9)?,
            r.get::<_, String>(10)?,
            r.get::<_, String>(11)?,
            r.get::<_, String>(12)?,
            rev,
            r.get::<_, String>(14)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (
            id,
            pid,
            scope_str,
            scope_id,
            preset_id,
            visual_style,
            lighting,
            color_palette,
            camera_grammar,
            lens_language,
            pacing,
            audio_mood,
            negative_prompt,
            rev,
            updated_at_ms,
        ) = row?;
        out.push(CreativeDirection {
            id,
            project_id: pid,
            scope_kind: DirectionScope::parse(&scope_str)?,
            scope_id,
            preset_id,
            visual_style,
            lighting,
            color_palette,
            camera_grammar,
            lens_language,
            pacing,
            audio_mood,
            negative_prompt,
            revision: u32::try_from(rev.max(1)).unwrap_or(1),
            updated_at_ms,
        });
    }
    Ok(out)
}

fn load_element_revs_and_assets(
    conn: &Connection,
    elem_ids: &[String],
) -> Result<(Vec<ElementRevision>, Vec<ElementAssetRecord>), CoreError> {
    let mut revs = Vec::new();
    let mut assets = Vec::new();
    for eid in elem_ids {
        let mut rstmt = conn.prepare(
            "SELECT id, element_id, revision_number, lifecycle, name, description, prompt_notes, created_at_ms
             FROM element_revisions WHERE element_id = ?1 ORDER BY revision_number ASC",
        )?;
        let rrows = rstmt.query_map(params![eid], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
            ))
        })?;
        for row in rrows {
            let (id, element_id, rev_num, lc, name, description, prompt_notes, created_at_ms) =
                row?;
            revs.push(ElementRevision {
                id,
                element_id,
                revision_number: u32::try_from(rev_num.max(1)).unwrap_or(1),
                lifecycle: ElementLifecycle::parse(&lc)?,
                name,
                description,
                prompt_notes,
                created_at_ms,
            });
        }

        let mut astmt = conn.prepare(
            "SELECT element_id, revision_number, asset_id, angle_label, is_cover, sort_order, created_at_ms
             FROM element_assets WHERE element_id = ?1 ORDER BY revision_number ASC, sort_order ASC",
        )?;
        let arows = astmt.query_map(params![eid], |r| {
            Ok(ElementAssetRecord {
                element_id: r.get(0)?,
                revision_number: u32::try_from(r.get::<_, i64>(1)?.max(1)).unwrap_or(1),
                asset_id: r.get(2)?,
                angle_label: r.get(3)?,
                is_cover: r.get::<_, i64>(4)? != 0,
                sort_order: u32::try_from(r.get::<_, i64>(5)?.max(0)).unwrap_or(0),
                created_at_ms: r.get(6)?,
            })
        })?;
        for row in arows {
            assets.push(row?);
        }
    }
    Ok((revs, assets))
}

fn load_media_assets_by_ids(
    conn: &Connection,
    asset_ids: &BTreeSet<String>,
) -> Result<Vec<MediaAsset>, CoreError> {
    struct RawAsset {
        id: String,
        project_id: Option<String>,
        kind_str: String,
        filename: String,
        mime_type: String,
        byte_size: i64,
        blob_sha256: String,
        thumbnail_sha256: Option<String>,
        width: Option<i64>,
        height: Option<i64>,
        duration_ms: Option<i64>,
        source: String,
        created_at_ms: String,
    }
    let mut out = Vec::with_capacity(asset_ids.len());
    for aid in asset_ids {
        let mut stmt = conn.prepare(
            "SELECT id, project_id, kind, filename, mime_type, byte_size, blob_sha256,
                    thumbnail_sha256, width, height, duration_ms, source, created_at_ms
             FROM media_assets WHERE id = ?1",
        )?;
        let mut rows = stmt.query_map(params![aid], |r| {
            Ok(RawAsset {
                id: r.get(0)?,
                project_id: r.get(1)?,
                kind_str: r.get(2)?,
                filename: r.get(3)?,
                mime_type: r.get(4)?,
                byte_size: r.get(5)?,
                blob_sha256: r.get(6)?,
                thumbnail_sha256: r.get(7)?,
                width: r.get(8)?,
                height: r.get(9)?,
                duration_ms: r.get(10)?,
                source: r.get(11)?,
                created_at_ms: r.get(12)?,
            })
        })?;
        if let Some(row) = rows.next() {
            let raw = row?;
            out.push(MediaAsset {
                id: raw.id,
                project_id: raw.project_id,
                kind: MediaKind::parse(&raw.kind_str)?,
                filename: raw.filename,
                mime_type: raw.mime_type,
                byte_size: raw.byte_size.max(0).to_string(),
                blob_sha256: raw.blob_sha256,
                thumbnail_sha256: raw.thumbnail_sha256,
                width: raw.width.and_then(|v| u32::try_from(v).ok()),
                height: raw.height.and_then(|v| u32::try_from(v).ok()),
                duration_ms: raw.duration_ms.and_then(|v| u32::try_from(v).ok()),
                source: raw.source,
                created_at_ms: raw.created_at_ms,
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::direction::UpsertCreativeDirectionRequest;
    use crate::library::{CreateElementRequest, ElementKind};
    use crate::production::CreateVideoRequest;
    use crate::secrets::SecretStore;
    use tempfile::TempDir;

    #[tokio::test]
    async fn rmproject_and_rmlibrary_round_trip_offline_and_reject_tampered_zips() {
        let src_dir = TempDir::new().expect("src dir");
        let src_store = StudioStore::open_in_dir(src_dir.path()).expect("src store");
        src_store.set_demo_providers(true);
        let secrets = SecretStore::isolated_file(src_dir.path().join("secrets.env"));

        let proj = src_store
            .create_project_with_description("Orbital Lighthouse", "1970s analog sci-fi mystery")
            .expect("project");
        src_store
            .upsert_creative_direction(UpsertCreativeDirectionRequest {
                project_id: proj.id.clone(),
                scope_kind: DirectionScope::Project,
                scope_id: proj.id.clone(),
                preset_id: Some("analog-scifi-70s".to_string()),
                visual_style: "1970s anamorphic sci-fi".to_string(),
                lighting: "Amber CRT glow".to_string(),
                color_palette: "Amber and charcoal".to_string(),
                camera_grammar: "Slow dolly".to_string(),
                lens_language: "35mm anamorphic".to_string(),
                pacing: "Deliberate".to_string(),
                audio_mood: "Analog synth hum".to_string(),
                negative_prompt: "modern neon".to_string(),
            })
            .expect("direction");

        let hero = src_store
            .create_library_element(CreateElementRequest {
                project_id: None,
                kind: ElementKind::Character,
                name: "Captain Mara".to_string(),
                description: "Seasoned station commander".to_string(),
                prompt_notes: "Amber flight jacket".to_string(),
                initial_asset_ids: Vec::new(),
            })
            .expect("hero");
        let img_tmp = src_dir.path().join("mara.png");
        crate::media::generate_demo_image(&img_tmp, "#f59e0b", 320, 180).expect("img");
        let asset = src_store
            .import_media_file(&img_tmp, None, "generated", "{}")
            .expect("asset");
        src_store
            .add_element_asset(&hero.id, &asset.id, "Front Hero", true)
            .expect("add angle");
        src_store
            .set_element_lifecycle(&hero.id, ElementLifecycle::Locked)
            .expect("lock");
        src_store
            .attach_to_project(&proj.id, "element", &hero.id)
            .expect("attach");
        let voice = src_store
            .create_library_element(CreateElementRequest {
                project_id: Some(proj.id.clone()),
                kind: ElementKind::Voice,
                name: "Mara's voice".to_string(),
                description: String::new(),
                prompt_notes: "low, steady alto".to_string(),
                initial_asset_ids: Vec::new(),
            })
            .expect("voice");
        src_store
            .cast_character_voice(&hero.id, Some(&voice.id))
            .expect("cast");
        src_store
            .set_voice_casting(&voice.id, "google", "gemini-tts", "Kore")
            .expect("voice casting");
        src_store
            .set_character_traits(
                &hero.id,
                &crate::casting::CharacterTraits {
                    age: "40s".into(),
                    hair: "cropped grey".into(),
                    ..Default::default()
                },
            )
            .expect("brief");
        src_store
            .set_cast_state(&hero.id, crate::casting::CastState::Cast)
            .expect("cast state");

        let video = src_store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Episode 1".to_string(),
                synopsis: String::new(),
                script_text:
                    "INT. BRIDGE - NIGHT\n\nAmber consoles hum.\n\nCAPTAIN MARA\nCheck Dock Four."
                        .to_string(),
            })
            .expect("video");
        let detail = src_store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze")
            .detail;
        src_store
            .generate_shot_take(&secrets, &detail.shots[0].id, "video", false)
            .await
            .expect("take");
        src_store
            .assemble_video_master(&video.id)
            .expect("assemble master");

        // A scene's set and a shot's blocking travel with the project.
        let blocked = crate::blocking::Blocking {
            camera: "from the hatch, facing the scope".into(),
            subjects: vec![crate::blocking::BlockedSubject {
                name: "Captain Mara".into(),
                place: "seated at the scope".into(),
                side: Some(crate::blocking::FrameSide::Left),
                looks_at: "the scope's screen".into(),
                gaze: Some(crate::blocking::Gaze::Down),
            }],
            foreground: String::new(),
            background: "the long window".into(),
        };
        {
            let conn = src_store.conn.lock().unwrap();
            conn.execute(
                "UPDATE shots SET blocking_json = ?2 WHERE id = ?1",
                rusqlite::params![detail.shots[0].id, blocked.to_column()],
            )
            .unwrap();
        }
        src_store
            .set_scene_staging(&detail.scenes[0].id, "The scope faces the long window.")
            .expect("set");

        // Export .rmproject & .rmlibrary
        let proj_zip = src_dir.path().join("orbital.rmproject");
        let zip_len = src_store
            .export_rmproject(&proj.id, &proj_zip)
            .expect("export rmproject");
        assert!(zip_len > 1000);

        let lib_zip = src_dir.path().join("cast.rmlibrary");
        src_store
            .export_rmlibrary(std::slice::from_ref(&hero.id), &[], &lib_zip)
            .expect("export rmlibrary");

        // Import into a completely separate fresh StudioStore!
        let dst_dir = TempDir::new().expect("dst dir");
        let dst_store = StudioStore::open_in_dir(dst_dir.path()).expect("dst store");
        dst_store.set_demo_providers(true);

        let imported = dst_store
            .import_rmproject(&proj_zip)
            .expect("import rmproject");
        // Voice casting survives the round trip, remapped to the new elements.
        let cast = dst_store
            .cast_voice_for(
                &imported.project.id,
                "CAPTAIN MARA",
                Some(("google", "gemini-tts")),
            )
            .expect("cast voice");
        assert_eq!(cast.description, "low, steady alto");
        assert_eq!(cast.voice_id.as_deref(), Some("Kore"));
        // So does the character's sheet.
        let dst_hero = dst_store
            .list_library_elements(Some(&imported.project.id), true, None)
            .expect("elements")
            .into_iter()
            .find(|e| e.name.eq_ignore_ascii_case("Captain Mara"))
            .expect("hero");
        let sheet = dst_store.character_sheet(&dst_hero.id).expect("sheet");
        assert_eq!(sheet.traits.hair, "cropped grey");
        assert_eq!(sheet.cast_state, crate::casting::CastState::Cast);
        assert_eq!(imported.project.name, "Orbital Lighthouse");
        assert_eq!(imported.imported_videos, 1);
        let dst_detail = dst_store
            .get_video_detail(
                &dst_store
                    .list_videos(&imported.project.id)
                    .expect("dst videos")[0]
                    .id,
            )
            .expect("dst detail");
        assert_eq!(
            dst_detail.scenes[0].staging,
            "The scope faces the long window."
        );
        assert_eq!(dst_detail.shots[0].blocking, blocked);
        assert!(imported.imported_shots >= 2);
        assert_eq!(imported.imported_takes, 1);
        assert!(imported.imported_blobs >= 2);

        let dst_videos = dst_store
            .list_videos(&imported.project.id)
            .expect("dst videos");
        assert_eq!(dst_videos.len(), 1);
        let dst_asm = dst_store
            .get_or_create_assembly(&dst_videos[0].id)
            .expect("dst assembly");
        assert!(dst_asm.master_blob_sha256.is_some());
        let master_path = dst_store
            .cas()
            .blob_path(dst_asm.master_blob_sha256.as_deref().unwrap())
            .expect("master blob path");
        assert!(master_path.is_file());

        // Import .rmlibrary into fresh store
        let lib_res = dst_store
            .import_rmlibrary(&lib_zip)
            .expect("import rmlibrary");
        assert_eq!(lib_res.imported_elements, 1);
        assert!(lib_res.imported_blobs >= 1);

        // Security check 1: path traversal zip MUST be rejected
        let mut evil_buf = Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut evil_buf);
            zw.start_file("../escape.txt", SimpleFileOptions::default())
                .unwrap();
            zw.write_all(b"evil").unwrap();
            zw.finish().unwrap();
        }
        assert!(
            dst_store
                .import_rmproject_bytes(evil_buf.get_ref())
                .is_err()
        );

        // Security check 2: tampered blob hash MUST be rejected AND leave zero bytes in CAS!
        let tampered_bytes = b"tampered attacker payload";
        let tampered_actual_sha = hex::encode(Sha256::digest(tampered_bytes));
        let mut bad_hash_buf = Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut bad_hash_buf);
            let fake_sha = "0".repeat(64);
            zw.start_file(format!("blobs/{fake_sha}"), SimpleFileOptions::default())
                .unwrap();
            zw.write_all(tampered_bytes).unwrap();
            zw.finish().unwrap();
        }
        assert!(
            dst_store
                .import_rmproject_bytes(bad_hash_buf.get_ref())
                .is_err()
        );
        assert!(
            !dst_store
                .cas()
                .blob_path(&tampered_actual_sha)
                .unwrap()
                .exists(),
            "rejected archive must NOT pollute CAS on disk"
        );

        // Security check 3: disallowed MIME type (text/html XSS) MUST be rejected!
        assert!(validate_safe_media_mime(MediaKind::Image, "text/html").is_err());
        assert!(validate_safe_media_mime(MediaKind::Image, "image/svg+xml").is_err());
        assert!(validate_safe_media_mime(MediaKind::Video, "video/mp4").is_ok());
    }
}
