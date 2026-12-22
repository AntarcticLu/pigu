//! Pure Rust agent tools, VS Code loopback bridge tools, and native MCP (stdio + Streamable HTTP/SSE) client.

pub mod builtins;
pub mod error;
pub mod mcp;
pub mod registry;
pub mod traits;
pub mod vscode;

pub use error::{ToolError, ToolResult};
pub use mcp::McpManager;
pub use registry::ToolRegistry;
pub use traits::{
    FormPrompter, PermissionCheckRequest, PermissionChecker, TodoItem, TodoStore, Tool,
    ToolContext, ToolOutput,
};
