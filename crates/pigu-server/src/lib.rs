//! Pure-Rust Axum HTTP/WebSocket/SSE server and embeddable Strangler-Fig router for Pigu.

pub mod auth;
pub mod error;
pub mod handlers;
pub mod notebook;
pub mod phase2_handlers;
pub mod phase3_handlers;
pub mod phase4_handlers;
pub mod router;
pub mod sdk_handlers;
pub mod state;

pub use router::{build_standalone_router, build_strangler_router, serve};
pub use state::{PiguServerConfig, PiguServerState};
