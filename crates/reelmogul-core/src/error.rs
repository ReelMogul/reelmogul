// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Error types for `reelmogul-core`.

use thiserror::Error;

/// Domain and persistence errors returned by `reelmogul-core`.
#[derive(Debug, Error)]
pub enum CoreError {
    /// Caller provided invalid input (e.g., an empty project name).
    #[error("invalid input: {0}")]
    InvalidInput(String),

    /// Could not determine a safe user data directory on this platform.
    #[error("unable to determine studio data directory; set REELMOGUL_DATA_DIR")]
    DataDirUnavailable,

    /// Database schema version is newer than this binary supports.
    #[error("unsupported database schema version {found} (max supported: {supported})")]
    UnsupportedSchemaVersion { found: i32, supported: i32 },

    /// Filesystem I/O failure while creating or accessing the studio storage root.
    #[error("storage I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// SQLite database error.
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),

    /// Internal lock poisoned after a prior panic.
    #[error("internal state lock poisoned")]
    LockPoisoned,
}
