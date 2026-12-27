//! Pure Rust Pigu core agent runtime: SSE event bus, agents, permissions, forms, and
//! explicit single-step session execution engine.

pub mod agent;
pub mod bus;
pub mod engine;
pub mod error;
pub mod form;
pub mod mcp_bridge;
pub mod permission;
pub mod sdk_tool;

pub use agent::AgentRegistry;
pub use bus::EventBus;
pub use engine::{SessionEngine, SessionEngineConfig};
pub use error::{CoreError, CoreResult};
pub use form::FormBroker;
pub use mcp_bridge::{BuiltinMcpBridge, McpBridgeLease, McpBridgeLeaseSpec};
pub use permission::PermissionBroker;
pub use sdk_tool::SdkToolBroker;
