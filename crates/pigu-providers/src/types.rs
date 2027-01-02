//! Unified LLM request, message, tool schema, and streaming chunk abstractions.

use std::path::PathBuf;

use async_trait::async_trait;
use pigu_schema::provider::ModelRef;
use pigu_schema::session::{ResponseFormat, TokenUsage};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::error::ProviderResult;

/// Tool schema advertised to the model during an LLM step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    /// Unique tool name (e.g. `"read"`, `"shell"`, `"render_html"`).
    pub name: String,
    /// Human-readable description of when and how to call the tool.
    pub description: String,
    /// JSON Schema object describing input parameters.
    pub parameters: Value,
}

/// Content part inside a user message (text, inline image, or inline binary file such as PDF/audio/video).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum UserContentPart {
    /// Plain UTF-8 text.
    Text(String),
    /// Base64-encoded image attachment.
    ImageBase64 {
        /// MIME type (e.g. `"image/png"`, `"image/jpeg"`).
        mime: String,
        /// Base64 payload without `data:` prefix.
        data: String,
    },
    /// Base64-encoded non-image multimodal document/media attachment (e.g. `application/pdf`, `audio/*`, `video/*`).
    FileBase64 {
        /// MIME type (e.g. `"application/pdf"`, `"audio/mpeg"`).
        mime: String,
        /// Base64 payload without `data:` prefix.
        data: String,
        /// Optional filename shown to providers supporting named file inputs.
        name: Option<String>,
    },
}

/// Content block inside an assistant history message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AssistantMessageBlock {
    /// Visible assistant text.
    Text(String),
    /// Reasoning/thinking summary.
    Reasoning(String),
    /// Reasoning/thinking block carrying provider-native replay metadata (Anthropic signature /
    /// `redacted_thinking`, Gemini `thoughtSignature`, `OpenAI` Responses `encrypted_content`).
    ReasoningNative {
        /// Visible reasoning/thinking summary text (may be empty for redacted blocks).
        text: String,
        /// Provider-owned replay metadata JSON object.
        native: Value,
    },
    /// Tool invocation emitted by the model.
    ToolCall {
        /// Call ID matched by subsequent [`ChatMessage::ToolResult`].
        id: String,
        /// Tool name.
        name: String,
        /// Parsed JSON arguments object.
        arguments: Value,
    },
}

/// Protocol-agnostic conversation message passed into [`ChatRequest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ChatMessage {
    /// User message containing text and optional multimodal image parts.
    User(Vec<UserContentPart>),
    /// Assistant step output containing text, reasoning, and/or tool calls.
    Assistant(Vec<AssistantMessageBlock>),
    /// Tool settlement result correlated by `tool_call_id`.
    ToolResult {
        /// Matching tool call ID from the prior assistant message.
        tool_call_id: String,
        /// Tool name.
        name: String,
        /// Text output returned to the model.
        content: String,
        /// True when the tool failed.
        is_error: bool,
    },
}

/// Optional per-step Pigu built-in MCP bridge configuration attached to native CLI invocations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeMcpBridgeConfig {
    /// Loopback Streamable-HTTP MCP URL (`http://127.0.0.1:<port>/mcp/<token>`).
    pub mcp_url: String,
    /// Optional collaboration-mode instructions (`SubAgent` / Team Swarm guidance) for CLIs.
    pub instructions: Option<String>,
    /// Active collaboration mode (`"single"`, `"subagent"`, or `"swarm"`).
    pub collaboration_mode: Option<String>,
}

/// Optional Pigu workbench context forwarded into native CLI agent invocations.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NativeCliContext {
    /// True when the active session agent is `plan` (read-only planning mode).
    pub plan_mode: bool,
    /// Formatted enabled Pigu persistent memories block, if any.
    pub memories: Option<String>,
    /// Formatted live VS Code active editor/selection context, if any.
    pub ide_context: Option<String>,
}

/// Parameters for one explicit LLM streaming step.
#[derive(Debug, Clone)]
pub struct ChatRequest {
    /// Resolved provider + model + optional reasoning effort variant.
    pub model: ModelRef,
    /// System prompt blocks concatenated in order.
    pub system: Vec<String>,
    /// Conversation history messages for this step.
    pub messages: Vec<ChatMessage>,
    /// Available tools for this step.
    pub tools: Vec<ToolDefinition>,
    /// Maximum output tokens to request.
    pub max_tokens: Option<u32>,
    /// Optional sampling temperature.
    pub temperature: Option<f64>,
    /// Optional structured output format constraint (`text`, `json_object`, or `json_schema`).
    pub response_format: Option<ResponseFormat>,
    /// Workspace working directory (used by native CLI engines).
    pub cwd: PathBuf,
    /// Owning Pigu session ID.
    pub session_id: String,
    /// Optional upstream native CLI session/thread ID for resume.
    pub native_session_id: Option<String>,
    /// Optional loopback Pigu Built-in MCP Bridge lease for native CLI engines.
    pub mcp_bridge: Option<NativeMcpBridgeConfig>,
    /// Optional workbench context (Plan mode, persistent memories, VS Code selection) for native CLIs.
    pub native_context: Option<NativeCliContext>,
}

/// Incremental streaming chunk yielded by any cloud HTTP protocol or native CLI runner.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamChunk {
    /// Incremental visible text delta.
    TextDelta(String),
    /// Incremental reasoning / thinking delta.
    ReasoningDelta(String),
    /// Provider-native replay metadata attached to the active reasoning/tool turn
    /// (Anthropic `signature`/`redactedData`, Gemini `thoughtSignature`, Responses `encryptedContent`).
    ReasoningMetadata(Value),
    /// Complete tool call emitted by the model.
    ToolCall {
        /// Tool call ID (`call_...`).
        id: String,
        /// Tool name.
        name: String,
        /// Parsed JSON input arguments.
        arguments: Value,
    },
    /// Provider-executed (native CLI) tool invocation started (rendered live as a card; engine does not re-execute).
    NativeToolStart {
        /// Stable tool call ID used to correlate start and finish updates.
        id: String,
        /// Normalized Pigu tool name (`shell`, `read`, `edit`, `write`, `patch`, `grep`, `glob`, `list`, `websearch`, `webfetch`, `subagent`, `todowrite`, `skill`, or MCP/custom tool name).
        name: String,
        /// Normalized JSON input arguments matching `session-ui` card renderers.
        input: Value,
        /// Optional provider metadata shown while running.
        metadata: Value,
    },
    /// Provider-executed (native CLI) tool invocation settled (completed or failed).
    NativeToolFinish {
        /// Matching tool call ID from `NativeToolStart` (or standalone ID if completed directly).
        id: String,
        /// Normalized Pigu tool name.
        name: String,
        /// Normalized JSON input arguments.
        input: Value,
        /// Captured text output (stdout, diff summary, search results, MCP output).
        output: String,
        /// Settled UI metadata (`status`, `exit`, `files`, `sessionID`, `todos`, etc.).
        metadata: Value,
        /// Optional error message when the native tool failed.
        error: Option<String>,
    },
    /// Token usage metrics reported by the provider.
    Usage(TokenUsage),
    /// Upstream conversation/thread ID discovered from a native CLI engine.
    NativeSessionId(String),
    /// End-of-stream finish reason (`"stop"`, `"tool-calls"`, `"length"`).
    Finish {
        /// Normalized finish reason.
        reason: String,
    },
}

/// Unified streaming interface implemented by cloud HTTP clients, native CLI engines, and test mocks.
#[async_trait]
pub trait LlmProvider: Send + Sync {
    /// Executes one explicit streaming step, sending incremental [`StreamChunk`] frames into `tx`.
    async fn stream(
        &self,
        request: ChatRequest,
        tx: mpsc::Sender<ProviderResult<StreamChunk>>,
        cancel: CancellationToken,
    ) -> ProviderResult<()>;
}

/// Parses a `data:<mime>;base64,<data>` URI into `(mime, base64_data)` if it represents an image.
#[must_use]
pub fn parse_image_data_uri(uri: &str) -> Option<(String, String)> {
    let rest = uri.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let mime = meta.strip_suffix(";base64")?;
    if !mime.starts_with("image/") || data.is_empty() {
        return None;
    }
    Some((mime.to_owned(), data.to_owned()))
}
