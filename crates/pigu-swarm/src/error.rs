//! Typed errors for `pigu-swarm` (`SubAgent`, Team/Swarm, Git worktree, and remote SSH execution).

use pigu_core::CoreError;

/// Result alias for `pigu-swarm` operations.
pub type SwarmResult<T> = Result<T, SwarmError>;

/// Errors raised by `SubAgent` delegation, Swarm coordination, worktrees, or remote SSH targets.
#[derive(Debug, thiserror::Error)]
pub enum SwarmError {
    /// Underlying core session engine error.
    #[error(transparent)]
    Core(#[from] CoreError),
    /// Invalid input or worker name validation failure.
    #[error("invalid swarm input: {0}")]
    InvalidInput(String),
    /// Requested Swarm, member, role, or remote server was not found.
    #[error("not found: {0}")]
    NotFound(String),
    /// Git worktree or merge failure.
    #[error("worktree error: {0}")]
    Worktree(String),
    /// Cross-SSH remote server communication failure.
    #[error("remote server ({server}) error: {message}")]
    Remote {
        /// Remote server display name or key.
        server: String,
        /// Error detail.
        message: String,
    },
    /// Filesystem IO error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// JSON serialization error.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}
