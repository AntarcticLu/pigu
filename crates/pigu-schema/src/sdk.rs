//! Cross-language SDK extension schemas: dynamic custom agents and callback tools.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::permission::PermissionRule;
use crate::provider::{AgentInfo, AgentMode, ModelRef, ProviderProtocol};
use crate::session::ToolOutputContent;

const fn default_agent_mode() -> AgentMode {
    AgentMode::Primary
}

fn default_tool_parameters_schema() -> Value {
    json!({
        "type": "object",
        "properties": {}
    })
}

/// Request payload for dynamically registering or updating a custom agent (`POST /api/agent`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentUpsertInput {
    /// Unique custom agent identifier (`[a-zA-Z0-9._-]`, must not overwrite built-in native agents).
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Optional short description of the agent's role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Execution mode (`primary`, `subagent`, or `all`; defaults to `primary`).
    #[serde(default = "default_agent_mode")]
    pub mode: AgentMode,
    /// Hide from default UI agent pickers.
    #[serde(default)]
    pub hidden: bool,
    /// Custom system prompt / persona instructions injected at the start of every step.
    #[serde(default, alias = "system", skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Optional preferred default model for sessions running this agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
    /// Optional sampling temperature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    /// Optional maximum tool-calling steps per turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<u32>,
    /// Optional permission rules controlling tool approvals for this agent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<PermissionRule>,
    /// Extra agent-specific options.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, Value>,
}

impl AgentUpsertInput {
    /// Converts this registration payload into a non-native [`AgentInfo`].
    #[must_use]
    pub fn into_agent_info(self) -> AgentInfo {
        AgentInfo {
            id: self.id,
            name: self.name,
            description: self.description,
            mode: self.mode,
            native: false,
            hidden: self.hidden,
            prompt: self.prompt,
            model: self.model,
            temperature: self.temperature,
            steps: self.steps,
            permissions: self.permissions,
            options: self.options,
        }
    }
}

/// Descriptor for an externally registered cross-language callback tool (`POST /api/sdk/tool`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SdkToolSpec {
    /// Unique tool name advertised to the model (`[a-zA-Z][a-zA-Z0-9_-]{0,63}`).
    pub name: String,
    /// Human-readable description instructing the model when and how to call this tool.
    pub description: String,
    /// JSON Schema describing the tool's input object.
    #[serde(default = "default_tool_parameters_schema")]
    pub parameters: Value,
    /// Optional session scope; when set, only advertised to that session.
    #[serde(rename = "sessionID", default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Optional SDK client owner identifier used for bulk cleanup on disconnect.
    #[serde(rename = "ownerID", default, skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<String>,
    /// Optional callback timeout in milliseconds (default `120_000`, clamped to `1_000..=600_000`).
    #[serde(rename = "timeoutMs", default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

/// Pending external SDK tool invocation emitted via `sdk.tool.requested` and `GET /api/sdk/tool/call`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SdkToolCallRequest {
    /// Unique invocation identifier used to submit the result (`sdkcall_...`).
    #[serde(rename = "callID")]
    pub call_id: String,
    /// Owning Pigu session ID.
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// Registered tool name being invoked.
    pub name: String,
    /// Parsed JSON input arguments supplied by the model.
    pub input: Value,
    /// Optional owner ID of the SDK client that registered this tool.
    #[serde(rename = "ownerID", default, skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<String>,
    /// Creation timestamp (Unix ms).
    pub created: i64,
}

/// Reply payload submitted by an SDK client via `POST /api/sdk/tool/call/{callID}/reply`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SdkToolCallReply {
    /// Tool output string or arbitrary JSON value (serialized to JSON when non-string).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    /// Optional structured output blocks (text, image, file) taking precedence over `output`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Vec<ToolOutputContent>>,
    /// Optional structured metadata preserved in the session transcript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    /// Optional error message; when present and non-empty, marks the tool call as failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Request payload for programmatically configuring a cloud LLM provider at runtime
/// (`POST /api/sdk/provider` and `provider.configure` RPC).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdkProviderConfigInput {
    /// Provider identifier (e.g. `"openai"`, `"anthropic"`, `"gemini"`, `"pigutoken"`, or custom slug).
    pub id: String,
    /// Optional human-readable provider display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Wire protocol (`"openai-chat"`, `"openai-responses"`, `"anthropic"`, or `"gemini"`).
    /// When omitted, inferred from `id` and `baseUrl`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<ProviderProtocol>,
    /// API key or bearer token used to authenticate upstream requests.
    #[serde(rename = "apiKey")]
    pub api_key: String,
    /// Optional custom API base URL (defaults to vendor official URL for known provider IDs).
    #[serde(
        rename = "baseUrl",
        alias = "baseURL",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub base_url: Option<String>,
    /// Optional HTTP/HTTPS/SOCKS5 proxy URL scoped specifically to this provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
    /// Optional explicit model IDs to register (if empty, uses vendor defaults / remote discovery).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    /// Optional default model ID to activate immediately for this provider.
    #[serde(
        rename = "defaultModel",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub default_model: Option<String>,
    /// When `true`, also persists the provider entry into `<config_dir>/pigu.json`.
    /// Defaults to `false` (ephemeral in-memory registration that leaves host config untouched).
    #[serde(default)]
    pub persist: bool,
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn sdk_tool_spec_defaults_parameters_schema() {
        let parsed: SdkToolSpec = serde_json::from_value(json!({
            "name": "lookup_order",
            "description": "Look up an order status"
        }))
        .unwrap();
        assert_eq!(parsed.name, "lookup_order");
        assert_eq!(parsed.parameters["type"], "object");
        assert!(parsed.session_id.is_none());
        assert!(parsed.owner_id.is_none());
    }

    #[test]
    fn agent_upsert_converts_to_non_native_agent_info() {
        let input: AgentUpsertInput = serde_json::from_value(json!({
            "id": "ops-ai",
            "name": "SRE Assistant",
            "prompt": "Check metrics first."
        }))
        .unwrap();
        let info = input.into_agent_info();
        assert_eq!(info.id, "ops-ai");
        assert!(!info.native);
        assert_eq!(info.mode, AgentMode::Primary);
        assert_eq!(info.prompt.as_deref(), Some("Check metrics first."));
    }
}
