//! Typed error definitions for the Tauri v2 desktop shell.

use serde::Serialize;

/// Top-level error type returned across Tauri command boundaries.
#[derive(Debug, thiserror::Error)]
pub enum DesktopError {
    /// SQLite persistence or migration failure.
    #[error("storage error: {0}")]
    Storage(#[from] rusqlite::Error),

    /// Filesystem or process I/O error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON serialization or payload shape error.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    /// Tauri runtime or window/webview API error.
    #[error("tauri error: {0}")]
    Tauri(#[from] tauri::Error),

    /// Sidecar startup or upstream connection failure.
    #[error("sidecar error: {0}")]
    Sidecar(String),

    /// Invalid or missing RPC input parameter.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    /// Structured plugin failure matching `PluginFailure` in the renderer contract.
    #[error("plugin error ({code}): {message}")]
    Plugin {
        /// Machine-readable error code (`unavailable`, `method`, `input`, `failed`, ...).
        code: String,
        /// Human-readable description.
        message: String,
    },

    /// Unrecognized or unsupported desktop RPC method tag.
    #[error("unsupported rpc method: {0}")]
    UnsupportedRpc(String),
}

#[derive(Serialize)]
struct SerializedError {
    code: Option<String>,
    message: String,
}

impl Serialize for DesktopError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let payload = match self {
            Self::Plugin { code, message } => SerializedError {
                code: Some(code.clone()),
                message: message.clone(),
            },
            other => SerializedError {
                code: None,
                message: other.to_string(),
            },
        };
        payload.serialize(serializer)
    }
}

/// Convenience result alias for desktop shell operations.
pub(crate) type DesktopResult<T> = Result<T, DesktopError>;
