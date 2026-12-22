//! Typed error enum for `pigu-mobile`.

use thiserror::Error;

/// Errors returned by Pigu mobile remote bot configuration, QR setup, migration codes, and connectors.
#[derive(Debug, Error)]
pub enum MobileError {
    /// Invalid request parameter or malformed credential/migration code.
    #[error("invalid mobile request: {0}")]
    InvalidInput(String),

    /// Robot ID or resource not found.
    #[error("mobile resource not found: {0}")]
    NotFound(String),

    /// Core session/agent engine failure.
    #[error("core error: {0}")]
    Core(#[from] pigu_core::CoreError),

    /// Database persistence error.
    #[error("database error: {0}")]
    Db(#[from] pigu_db::DbError),

    /// Provider / voice transcription error.
    #[error("provider error: {0}")]
    Provider(#[from] pigu_providers::ProviderError),

    /// Outbound HTTP or WebSocket transport failure.
    #[error("transport error: {0}")]
    Transport(String),

    /// Filesystem I/O failure.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Convenience result alias for `pigu-mobile`.
pub type MobileResult<T> = Result<T, MobileError>;
