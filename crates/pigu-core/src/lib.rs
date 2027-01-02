//! Pure Rust Pigu core agent runtime: SSE event bus, agents, permissions, forms, pluggable async
//! [`SessionStore`], dynamic [`ContextInjector`], and explicit single-step session execution engine.

pub mod agent;
pub mod bus;
pub mod context;
pub mod engine;
pub mod error;
pub mod form;
pub mod mcp_bridge;
pub mod permission;
pub mod sdk_tool;
pub mod store;

pub use agent::AgentRegistry;
pub use bus::{EventBus, SessionEventSubscription};
pub use context::{ContextInjectRequest, ContextInjector};
pub use engine::{RunTurnOptions, RunTurnOutcome, SessionEngine, SessionEngineConfig};
pub use error::{CoreError, CoreResult};
pub use form::FormBroker;
pub use mcp_bridge::{BuiltinMcpBridge, McpBridgeLease, McpBridgeLeaseSpec};
pub use permission::PermissionBroker;
pub use sdk_tool::SdkToolBroker;
pub use store::{SessionStore, SqliteSessionStore};
