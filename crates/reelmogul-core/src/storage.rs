// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Native storage layer: SQLite metadata catalog and SHA-256 content-addressable blobs.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, TransactionBehavior, params};

use crate::error::CoreError;
use crate::project::{PingInfo, Project};

/// Environment variable overriding the studio storage root directory.
pub const DATA_DIR_ENV: &str = "REELMOGUL_DATA_DIR";

const SCHEMA_VERSION: i32 = 1;

/// Thread-safe native studio metadata store backed by SQLite (WAL + FULL sync).
pub struct StudioStore {
    data_dir: PathBuf,
    conn: Mutex<Connection>,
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

        let db_path = data_dir.join("studio.sqlite");
        let mut conn = Connection::open(&db_path)?;

        // Configure busy_timeout BEFORE pragmas that acquire write locks (such as WAL).
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;

        migrate(&mut conn)?;

        Ok(Self {
            data_dir,
            conn: Mutex::new(conn),
        })
    }

    /// Returns the resolved root directory for this store.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Returns engine status and current persisted project count.
    pub fn ping(&self) -> Result<PingInfo, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM projects", [], |row| row.get(0))?;
        let project_count = u32::try_from(count).unwrap_or(u32::MAX);

        Ok(PingInfo {
            status: "ok".to_string(),
            version: crate::version().to_string(),
            data_dir: self.data_dir.display().to_string(),
            project_count,
        })
    }

    /// Creates and persists a new project with a validated non-empty name.
    pub fn create_project(&self, name: &str) -> Result<Project, CoreError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(CoreError::InvalidInput(
                "project name must not be empty".to_string(),
            ));
        }

        let now_ms = unix_millis();
        let created_at_ms = now_ms.to_string();

        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let entropy: String =
            conn.query_row("SELECT lower(hex(randomblob(8)))", [], |row| row.get(0))?;
        let id = format!("proj-{now_ms}-{entropy}");

        conn.execute(
            "INSERT INTO projects (id, name, created_at_ms) VALUES (?1, ?2, ?3)",
            params![id, trimmed, created_at_ms],
        )?;

        Ok(Project {
            id,
            name: trimmed.to_string(),
            created_at_ms,
        })
    }

    /// Lists all persisted projects ordered from oldest to newest.
    pub fn list_projects(&self) -> Result<Vec<Project>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut stmt =
            conn.prepare("SELECT id, name, created_at_ms FROM projects ORDER BY rowid ASC")?;
        let rows = stmt.query_map([], |row| {
            Ok(Project {
                id: row.get(0)?,
                name: row.get(1)?,
                created_at_ms: row.get(2)?,
            })
        })?;

        let mut projects = Vec::new();
        for row in rows {
            projects.push(row?);
        }
        Ok(projects)
    }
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

    if current < SCHEMA_VERSION {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS projects (
                 id TEXT PRIMARY KEY,
                 name TEXT NOT NULL,
                 created_at_ms TEXT NOT NULL
             );
             PRAGMA user_version = 1;",
        )?;
    }

    tx.commit()?;
    Ok(())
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

fn unix_millis() -> u128 {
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
        let info = store.ping().expect("ping");

        assert_eq!(info.status, "ok");
        assert_eq!(info.version, crate::version());
        assert_eq!(info.project_count, 0);
        assert_eq!(info.data_dir, dir.path().display().to_string());
    }

    #[test]
    fn create_and_list_projects_persists_across_reopen() {
        let dir = TempDir::new().expect("temp dir");

        let created = {
            let store = StudioStore::open_in_dir(dir.path()).expect("open store");
            let p1 = store
                .create_project("  Frontier Station  ")
                .expect("create p1");
            let p2 = store.create_project("Noir Detective").expect("create p2");
            assert_eq!(p1.name, "Frontier Station");
            assert_ne!(p1.id, p2.id);
            vec![p1, p2]
        };

        // Reopen on the same directory to verify SQLite durability across restart.
        let reopened = StudioStore::open_in_dir(dir.path()).expect("reopen store");
        let listed = reopened.list_projects().expect("list");
        assert_eq!(listed, created);

        let info = reopened.ping().expect("ping");
        assert_eq!(info.project_count, 2);
    }

    #[test]
    fn rejects_blank_project_name() {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path()).expect("open store");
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
