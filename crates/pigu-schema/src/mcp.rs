//! Model Context Protocol (MCP) server configuration, runtime status, tool, and resource schemas.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Runtime connection status of an MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum McpStatus {
    /// Connected and tools/resources discovered.
    Connected,
    /// Configured but currently disconnected/disabled.
    Disabled,
    /// Connection or handshake failed.
    Failed {
        /// Human-readable error message.
        error: String,
    },
    /// Remote server requires OAuth or credential authentication.
    NeedsAuth,
}

/// Configuration for registering a local (stdio) or remote (Streamable HTTP / SSE) MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum McpServerConfig {
    /// Local child process communicating via JSON-RPC 2.0 over stdin/stdout.
    Local {
        /// Executable and argument vector (at least one entry).
        command: Vec<String>,
        /// Optional extra environment variables passed to the subprocess.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        environment: BTreeMap<String, String>,
        /// Optional working directory override.
        #[serde(skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        /// Whether the server auto-connects on startup (defaults to `true`).
        #[serde(default = "default_enabled")]
        enabled: bool,
        /// Optional `OpenCode`/Claude compatibility flag; when `Some(true)` overrides `enabled`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        disabled: Option<bool>,
        /// Optional timeout in milliseconds for handshake/tool calls (accepts integer or phased object).
        #[serde(
            default,
            deserialize_with = "deserialize_mcp_timeout",
            skip_serializing_if = "Option::is_none"
        )]
        timeout: Option<u64>,
    },
    /// Remote MCP server accessed over Streamable HTTP / SSE.
    Remote {
        /// Endpoint URL (e.g. `https://example.com/mcp` or `http://127.0.0.1:8080/mcp`).
        url: String,
        /// Optional custom HTTP headers (e.g. `Authorization`).
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
        /// Whether the server auto-connects on startup (defaults to `true`).
        #[serde(default = "default_enabled")]
        enabled: bool,
        /// Optional `OpenCode`/Claude compatibility flag; when `Some(true)` overrides `enabled`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        disabled: Option<bool>,
        /// Optional timeout in milliseconds (accepts integer or phased object).
        #[serde(
            default,
            deserialize_with = "deserialize_mcp_timeout",
            skip_serializing_if = "Option::is_none"
        )]
        timeout: Option<u64>,
    },
}

fn default_enabled() -> bool {
    true
}

fn deserialize_mcp_timeout<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<Value>::deserialize(deserializer)?;
    let Some(val) = opt else {
        return Ok(None);
    };
    if let Some(ms) = val.as_u64() {
        return Ok(Some(ms));
    }
    if let Some(obj) = val.as_object() {
        let best = ["execution", "catalog", "startup"]
            .iter()
            .filter_map(|k| obj.get(*k).and_then(Value::as_u64))
            .max();
        return Ok(best);
    }
    Ok(None)
}

impl McpServerConfig {
    /// Returns whether this MCP server is marked enabled in configuration.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        match self {
            Self::Local {
                enabled, disabled, ..
            }
            | Self::Remote {
                enabled, disabled, ..
            } => match disabled {
                Some(d) => !*d,
                None => *enabled,
            },
        }
    }
}

/// One tool exposed by a connected MCP server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpToolInfo {
    /// Raw MCP tool name.
    pub name: String,
    /// Optional human-readable description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// JSON Schema for tool input arguments.
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
}

/// One resource exposed by a connected MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpResourceInfo {
    /// Resource URI (e.g. `file:///...` or `mcp://...`).
    pub uri: String,
    /// Resource display name.
    pub name: String,
    /// Optional description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Optional MIME type.
    #[serde(rename = "mimeType", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

/// Wire-compatible server status entry returned by `GET /api/mcp`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpServerInfo {
    /// Unique MCP server name.
    pub name: String,
    /// Configured transport.
    pub config: McpServerConfig,
    /// Current runtime connection status.
    pub status: McpStatus,
    /// Discovered tools when connected.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<McpToolInfo>,
    /// Discovered resources when connected.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<McpResourceInfo>,
}

/// Request payload for `PUT /api/mcp/{server}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAddInput {
    /// MCP server transport configuration.
    pub config: McpServerConfig,
}

/// Entry returned by `GET /api/mcp/resource`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpResourceCatalogEntry {
    /// Owning MCP server name.
    pub server: String,
    /// Resource metadata.
    pub resource: McpResourceInfo,
}

/// One URI template exposed by a connected MCP server via `resources/templates/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpResourceTemplateInfo {
    /// RFC 6570 URI template.
    #[serde(rename = "uriTemplate")]
    pub uri_template: String,
    /// Display name.
    pub name: String,
    /// Optional description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Optional MIME type.
    #[serde(rename = "mimeType", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

/// Entry returned in the `templates` array of `GET /api/mcp/resource`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpResourceTemplateCatalogEntry {
    /// Owning MCP server name.
    pub server: String,
    /// Resource template metadata.
    pub template: McpResourceTemplateInfo,
}
