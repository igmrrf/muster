//! Typed errors for `muster-store` using `thiserror`.

use muster_core::DomainError;
use thiserror::Error;

/// Errors returned by [`crate::Store`] and repository operations.
#[derive(Debug, Error)]
pub enum StoreError {
    /// Underlying SQLite error.
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    /// Domain validation or invariant error from `muster-core`.
    #[error("domain error: {0}")]
    Domain(#[from] DomainError),

    /// JSON serialization/deserialization error for structured columns or audit snapshots.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    /// Requested entity was not found.
    #[error("{entity} not found: {id}")]
    NotFound { entity: &'static str, id: String },

    /// Database schema version is newer than this binary supports.
    #[error(
        "database schema version {current} is newer than supported version {latest}; please upgrade Muster"
    )]
    UnsupportedSchemaVersion { current: i32, latest: i32 },

    /// Schema migration failed at a specific version.
    #[error("migration v{version} ({name}) failed: {source}")]
    Migration {
        version: i32,
        name: &'static str,
        #[source]
        source: rusqlite::Error,
    },

    /// Corrupted or unexpected value stored in the database.
    #[error("invalid stored data in {context}: {reason}")]
    InvalidData {
        context: &'static str,
        reason: String,
    },

    /// Undo or redo could not be applied cleanly.
    #[error("undo/redo failed for batch `{batch_id}`: {reason}")]
    Undo { batch_id: String, reason: String },
}
