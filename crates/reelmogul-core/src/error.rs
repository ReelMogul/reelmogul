//! Error types for `reelmogul-core`.

use thiserror::Error;

/// Domain and persistence errors returned by `reelmogul-core`.
#[derive(Debug, Error)]
pub enum CoreError {
    /// Caller provided invalid input (e.g., an empty project name).
    #[error("invalid input: {0}")]
    InvalidInput(String),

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
