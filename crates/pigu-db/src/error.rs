//! Typed error definitions for `pigu-db`.

use std::path::PathBuf;

/// Result alias for `pigu-db` operations.
pub type DbResult<T> = Result<T, DbError>;

/// Errors returned by the Pigu SQLite persistence layer.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    /// Underlying SQLite error.
    #[error("database error: {0}")]
    Sql(#[from] rusqlite::Error),
    /// Filesystem IO error during path setup or atomic migration.
    #[error("database io error: {0}")]
    Io(#[from] std::io::Error),
    /// JSON serialization/deserialization error for JSON columns.
    #[error("database json error: {0}")]
    Json(#[from] serde_json::Error),
    /// Legacy database backup/migration failure.
    #[error("failed migrating legacy database from {source_path} to {target_path}: {reason}")]
    Migration {
        /// Legacy database path.
        source_path: PathBuf,
        /// Destination `pigu.db` path.
        target_path: PathBuf,
        /// Underlying failure explanation.
        reason: String,
    },
    /// Project ID was not found in the database.
    #[error("project not found: {0}")]
    ProjectNotFound(String),
    /// Session ID was not found in the database.
    #[error("session not found: {0}")]
    SessionNotFound(String),
    /// Message ID was not found in the database.
    #[error("message not found: {0}")]
    MessageNotFound(String),
    /// Durable inbox ID conflict (already delivered, cross-session, cross-type, or missing pending row).
    #[error("inbox conflict for {id}: {reason}")]
    InboxConflict {
        /// Conflicting inbox / message ID.
        id: String,
        /// Explanation of the conflict.
        reason: String,
    },
    /// Saved permission row was not found.
    #[error("saved permission not found: {0}")]
    PermissionNotFound(String),
    /// Saved permission `(project_id, action, resource)` uniqueness conflict.
    #[error("saved permission conflict for {action} on {resource}")]
    PermissionConflict {
        /// Action name.
        action: String,
        /// Resource pattern.
        resource: String,
    },
    /// Internal mutex poisoned.
    #[error("database connection lock poisoned")]
    LockPoisoned,
    /// Generic persistence backend error (e.g. external `GaussDB` / Postgres / network store).
    #[error("store backend error: {0}")]
    Backend(String),
    /// Optional persistence capability is not supported by this store backend.
    #[error("store operation not supported: {0}")]
    Unsupported(&'static str),
}
