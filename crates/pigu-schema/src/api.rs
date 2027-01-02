//! Common HTTP API envelopes, location references, server metadata, and tagged errors.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Public location reference returned inside location-scoped API responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocationRef {
    /// Absolute directory path of the resolved location.
    pub directory: String,
}

/// Standard location-scoped response wrapper: `{ "location": { "directory": ... }, "data": ... }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocationResponse<T> {
    /// Resolved request location.
    pub location: LocationRef,
    /// Endpoint payload.
    pub data: T,
}

impl<T> LocationResponse<T> {
    /// Wraps `data` with its resolved `directory`.
    #[must_use]
    pub fn new(directory: impl Into<String>, data: T) -> Self {
        Self {
            location: LocationRef {
                directory: directory.into(),
            },
            data,
        }
    }
}

/// Temporary paths reported by `/api/info`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerPaths {
    /// Host temporary directory path.
    pub tmp: String,
}

/// Optional server capability flags reported by `/api/info`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerCapabilities {
    /// Whether persistent session-scoped PTY terminals are supported.
    #[serde(rename = "persistentPty", skip_serializing_if = "Option::is_none")]
    pub persistent_pty: Option<bool>,
}

/// Response payload for `GET /api/info`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfo {
    /// Pigu server version string.
    pub version: String,
    /// Current OS process ID.
    pub pid: u32,
    /// Machine hostname when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    /// Active listen URLs.
    pub urls: Vec<String>,
    /// Key runtime paths.
    pub paths: ServerPaths,
    /// Advertised server capabilities.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<ServerCapabilities>,
}

/// Response payload for `GET /global/health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    /// Always `true` when the Pigu server is ready.
    pub healthy: bool,
    /// Pigu server version string.
    pub version: String,
    /// Backend engine identifier (`"pigu-rust"`).
    pub engine: String,
}

/// Request payload for `POST /api/rpc/{rpcID}/{method}`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RpcCallInput {
    /// Method-specific JSON input value.
    #[serde(default)]
    pub input: Option<Value>,
}

/// Response payload for `POST /api/rpc/{rpcID}/{method}`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RpcCallOutput {
    /// Method-specific JSON output value (omitted when undefined).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
}

/// Detail block for `WorktreeError` responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeErrorData {
    /// Human-readable error detail.
    pub message: String,
    /// True when removing a dirty worktree requires `force: true`.
    #[serde(rename = "forceRequired", skip_serializing_if = "Option::is_none")]
    pub force_required: Option<bool>,
}

/// Tagged API error wire representation matching the desktop client contract.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub enum ApiErrorBody {
    /// Requested location directory does not exist (404).
    LocationNotFoundError {
        /// Missing location ref.
        location: LocationRef,
        /// Human-readable error message.
        message: String,
    },
    /// Invalid client input (400).
    InvalidRequestError {
        /// Human-readable error message.
        message: String,
        /// Optional machine-readable error kind.
        #[serde(skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
        /// Optional offending field name.
        #[serde(skip_serializing_if = "Option::is_none")]
        field: Option<String>,
    },
    /// Missing file or directory (404).
    FileNotFoundError {
        /// Requested path.
        path: String,
        /// Human-readable error message.
        message: String,
    },
    /// Missing project ID (404).
    ProjectNotFoundError {
        /// Requested project ID.
        #[serde(rename = "projectID")]
        project_id: String,
        /// Human-readable error message.
        message: String,
    },
    /// Missing PTY session ID (404).
    PtyNotFoundError {
        /// Requested PTY ID.
        #[serde(rename = "ptyID")]
        pty_id: String,
        /// Human-readable error message.
        message: String,
    },
    /// Missing/invalid authorization or ticket header (403).
    ForbiddenError {
        /// Human-readable error message.
        message: String,
    },
    /// Resource conflict such as VCS already initialized (409).
    ConflictError {
        /// Human-readable error message.
        message: String,
        /// Optional conflicting resource path or ID.
        #[serde(skip_serializing_if = "Option::is_none")]
        resource: Option<String>,
    },
    /// Temporary dependency/service unavailability (503).
    ServiceUnavailableError {
        /// Human-readable error message.
        message: String,
        /// Optional service identifier.
        #[serde(skip_serializing_if = "Option::is_none")]
        service: Option<String>,
    },
    /// Unsupported VCS init provider (501).
    VcsInitNotSupportedError {
        /// Provider ID.
        #[serde(rename = "providerID")]
        provider_id: String,
        /// Human-readable error message.
        message: String,
    },
    /// Worktree operation failure (400).
    WorktreeError {
        /// Constant `"WorktreeError"` discriminator.
        name: String,
        /// Structured error payload.
        data: WorktreeErrorData,
    },
    /// RPC domain error (400).
    RpcError {
        /// Dotted RPC error type (e.g., `"rpc.method_not_found"`).
        #[serde(rename = "type")]
        kind: String,
        /// Human-readable error message.
        message: String,
        /// Optional extra error payload.
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<Value>,
    },
    /// RPC internal failure (500).
    RpcInternalError {
        /// Dotted RPC internal error type (`"rpc.internal"` or `"rpc.invalid_output"`).
        #[serde(rename = "type")]
        kind: String,
        /// Human-readable error message.
        message: String,
    },
    /// Missing authentication credentials (401).
    UnauthorizedError {
        /// Human-readable error message.
        message: String,
    },
    /// Missing session ID (404).
    SessionNotFoundError {
        /// Requested session ID.
        #[serde(rename = "sessionID")]
        session_id: String,
        /// Human-readable error message.
        message: String,
    },
    /// Missing message ID (404).
    MessageNotFoundError {
        /// Requested message ID.
        #[serde(rename = "messageID")]
        message_id: String,
        /// Human-readable error message.
        message: String,
    },
    /// Missing provider ID (404).
    ProviderNotFoundError {
        /// Requested provider ID.
        #[serde(rename = "providerID")]
        provider_id: String,
        /// Human-readable error message.
        message: String,
    },
    /// Missing agent ID (404).
    AgentNotFoundError {
        /// Requested agent ID.
        #[serde(rename = "agentID")]
        agent_id: String,
        /// Human-readable error message.
        message: String,
    },
    /// Missing MCP server name (404).
    McpServerNotFoundError {
        /// Requested MCP server name.
        server: String,
        /// Human-readable error message.
        message: String,
    },
    /// Missing permission request ID (404).
    PermissionNotFoundError {
        /// Requested permission request ID.
        #[serde(rename = "requestID")]
        request_id: String,
        /// Human-readable error message.
        message: String,
    },
    /// Missing saved permission ID (404).
    PermissionSavedNotFoundError {
        /// Requested saved permission ID.
        id: String,
        /// Human-readable error message.
        message: String,
    },
    /// Missing interactive form ID (404).
    FormNotFoundError {
        /// Requested form ID.
        id: String,
        /// Human-readable error message.
        message: String,
    },
    /// Interactive form already answered or cancelled (409).
    FormAlreadySettledError {
        /// Already-settled form ID.
        id: String,
        /// Human-readable error message.
        message: String,
    },
    /// Operation cannot run while session is busy (409).
    SessionBusyError {
        /// Busy session ID.
        #[serde(rename = "sessionID")]
        session_id: String,
        /// Human-readable error message.
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_location_response_wire_shape() {
        let wrapped = LocationResponse::new("/tmp/project", vec!["a", "b"]);
        let json = serde_json::to_value(&wrapped).ok();
        assert_eq!(
            json,
            Some(serde_json::json!({
                "location": { "directory": "/tmp/project" },
                "data": ["a", "b"]
            }))
        );
    }

    #[test]
    fn serializes_tagged_file_not_found_error() {
        let err = ApiErrorBody::FileNotFoundError {
            path: "missing.txt".into(),
            message: "File not found: missing.txt".into(),
        };
        let json = serde_json::to_value(&err).ok();
        assert_eq!(
            json,
            Some(serde_json::json!({
                "_tag": "FileNotFoundError",
                "path": "missing.txt",
                "message": "File not found: missing.txt"
            }))
        );
    }
}
