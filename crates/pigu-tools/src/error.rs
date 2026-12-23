//! Typed errors for tool execution, permission denials, VS Code bridge, and MCP clients.

use pigu_schema::session::SessionError;

/// Result alias for `pigu-tools`.
pub type ToolResult<T> = Result<T, ToolError>;

/// Errors returned during tool parameter validation, permission checks, or execution.
#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    /// Unknown tool name.
    #[error("tool not found: {0}")]
    NotFound(String),
    /// Invalid or missing tool input argument.
    #[error("invalid tool input: {0}")]
    InvalidInput(String),
    /// Permission was rejected by policy or user.
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    /// Underlying execution error.
    #[error("tool execution failed: {0}")]
    Execution(String),
    /// Operation cancelled by user or timeout.
    #[error("tool cancelled")]
    Cancelled,
    /// MCP server was not found.
    #[error("MCP server not found: {0}")]
    McpNotFound(String),
    /// MCP transport or protocol failure.
    #[error("MCP error ({server}): {message}")]
    McpProtocol {
        /// MCP server name.
        server: String,
        /// Failure detail.
        message: String,
    },
    /// IO error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

impl ToolError {
    /// Converts this tool error into a structured [`SessionError`].
    #[must_use]
    pub fn to_session_error(&self) -> SessionError {
        let error_type = match self {
            Self::PermissionDenied(_) => "permission_denied",
            Self::Cancelled => "interrupted",
            Self::InvalidInput(_) => "invalid_tool_input",
            Self::NotFound(_) => "tool_not_found",
            Self::McpNotFound(_) | Self::McpProtocol { .. } => "mcp_error",
            Self::Execution(_) | Self::Io(_) => "tool_error",
        };
        SessionError {
            error_type: error_type.to_owned(),
            message: self.to_string(),
            status: None,
            response: None,
            retry_after_ms: None,
        }
    }
}
