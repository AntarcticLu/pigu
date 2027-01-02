//! Typed domain errors for `pigu-core`.

use pigu_db::DbError;
use pigu_providers::ProviderError;
use pigu_tools::ToolError;

/// Result alias for `pigu-core` operations.
pub type CoreResult<T> = Result<T, CoreError>;

/// Errors raised by the Pigu session execution engine, brokers, and registries.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    /// Persistence layer failure.
    #[error(transparent)]
    Db(#[from] DbError),
    /// Provider routing or streaming failure.
    #[error(transparent)]
    Provider(#[from] ProviderError),
    /// Tool execution failure.
    #[error(transparent)]
    Tool(#[from] ToolError),
    /// Unknown session ID.
    #[error("session not found: {0}")]
    SessionNotFound(String),
    /// Session is currently running and cannot accept this mutation yet.
    #[error("session is busy: {0}")]
    SessionBusy(String),
    /// Unknown message ID.
    #[error("message not found: {0}")]
    MessageNotFound(String),
    /// Unknown agent ID.
    #[error("agent not found: {0}")]
    AgentNotFound(String),
    /// Unknown permission request ID.
    #[error("permission request not found: {0}")]
    PermissionNotFound(String),
    /// Unknown saved permission ID.
    #[error("saved permission not found: {0}")]
    PermissionSavedNotFound(String),
    /// Unknown form ID.
    #[error("form not found: {0}")]
    FormNotFound(String),
    /// Form was already answered or cancelled.
    #[error("form already settled: {0}")]
    FormAlreadySettled(String),
    /// Unknown SDK callback tool name.
    #[error("sdk tool not found: {0}")]
    SdkToolNotFound(String),
    /// Unknown or already-settled SDK callback tool call ID.
    #[error("sdk tool call not found: {0}")]
    SdkToolCallNotFound(String),
    /// Conflict error (e.g. duplicate inbox ID or already-settled form).
    #[error("conflict ({resource}): {message}")]
    Conflict {
        /// Conflicting resource ID.
        resource: String,
        /// Explanation.
        message: String,
    },
    /// Invalid request parameter.
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    /// No configured model available to execute a step.
    #[error("no model configured: {0}")]
    NoModelConfigured(String),
}
