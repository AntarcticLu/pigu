//! Typed errors for `pigu-pty` host IO services.

/// Result alias for `pigu-pty` operations.
pub type HostResult<T> = Result<T, HostError>;

/// Errors returned by filesystem, Git, worktree, skill, memory, or PTY operations.
#[derive(Debug, thiserror::Error)]
pub enum HostError {
    /// Requested file or directory does not exist or escapes location confinement.
    #[error("not found: {path}")]
    NotFound {
        /// Offending path.
        path: String,
    },
    /// Requested location root directory does not exist.
    #[error("location not found: {directory}")]
    LocationNotFound {
        /// Missing directory path.
        directory: String,
    },
    /// Invalid request parameter.
    #[error("{message}")]
    InvalidInput {
        /// Human-readable reason.
        message: String,
        /// Optional error kind code.
        kind: Option<String>,
        /// Optional field name.
        field: Option<String>,
    },
    /// Operation conflicts with existing state (e.g., VCS already initialized).
    #[error("{message}")]
    Conflict {
        /// Human-readable message.
        message: String,
        /// Conflicting resource path.
        resource: Option<String>,
    },
    /// Git / VCS diff or base resolution failure.
    #[error("{0}")]
    Vcs(String),
    /// Worktree creation, removal, or discovery error.
    #[error("{message}")]
    Worktree {
        /// Human-readable reason.
        message: String,
        /// Whether retrying with `force: true` is required.
        force_required: bool,
    },
    /// Requested PTY session does not exist.
    #[error("PTY session not found: {pty_id}")]
    PtyNotFound {
        /// Missing PTY ID.
        pty_id: String,
    },
    /// Requested PTY session has already exited.
    #[error("PTY session exited: {pty_id}")]
    PtyExited {
        /// Exited PTY ID.
        pty_id: String,
    },
    /// Underlying IO or process spawn failure.
    #[error("host io error: {0}")]
    Io(#[from] std::io::Error),
    /// General service unavailability or runtime failure.
    #[error("{message}")]
    Unavailable {
        /// Service name.
        service: String,
        /// Human-readable message.
        message: String,
    },
}
