//! Provider, model, and agent schemas for Pigu's 4 cloud protocols and 9 native CLI engines.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::permission::PermissionRule;

/// Wire protocol family used to stream completions from a provider/model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProviderProtocol {
    /// `OpenAI` Chat Completions (`/v1/chat/completions`, covers `PiguToken`, `DeepSeek`, `OpenRouter`, `Ollama`, custom).
    #[serde(rename = "openai-chat")]
    OpenAiChat,
    /// `OpenAI` Responses API (`/v1/responses`).
    #[serde(rename = "openai-responses")]
    OpenAiResponses,
    /// Anthropic Messages API (`/v1/messages`).
    #[serde(rename = "anthropic")]
    Anthropic,
    /// Google Gemini `streamGenerateContent?alt=sse`.
    #[serde(rename = "gemini")]
    Gemini,
    /// Local or remote native CLI agent subprocess (`claude`, `codex`, `agy`, `deepseek-harness`, etc.).
    #[serde(rename = "native-cli")]
    NativeCli,
}

impl ProviderProtocol {
    /// Canonical protocol identifier string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiChat => "openai-chat",
            Self::OpenAiResponses => "openai-responses",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::NativeCli => "native-cli",
        }
    }
}

/// Supported model modality classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderModality {
    /// Text chat / code generation.
    Text,
    /// Image generation / vision.
    Image,
    /// Video generation.
    Video,
    /// Speech / audio transcription & synthesis.
    Audio,
    /// PDF document understanding.
    Pdf,
}

/// Reference selecting a concrete model from a provider (plus optional reasoning effort variant).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ModelRef {
    /// Model identifier within the provider (e.g. `"claude-sonnet-4-6"`, `"gpt-5.4"`, `"deepseek-chat"`).
    pub id: String,
    /// Provider identifier (e.g. `"pigutoken"`, `"openai"`, `"anthropic"`, `"google"`, `"codex"`).
    #[serde(rename = "providerID")]
    pub provider_id: String,
    /// Optional reasoning/effort variant (`"low"`, `"medium"`, `"high"`, `"xhigh"`, `"max"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
}

/// Per-million-token pricing table for a model.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelCost {
    /// Input token cost (USD per 1M tokens).
    pub input: f64,
    /// Output token cost (USD per 1M tokens).
    pub output: f64,
    /// Prompt-cache read cost (USD per 1M tokens).
    #[serde(rename = "cacheRead", default)]
    pub cache_read: f64,
    /// Prompt-cache write cost (USD per 1M tokens).
    #[serde(rename = "cacheWrite", default)]
    pub cache_write: f64,
}

/// Context window and output limits for a model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelLimit {
    /// Total context window size in tokens.
    pub context: u64,
    /// Optional maximum input tokens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    /// Maximum output tokens per step.
    pub output: u64,
}

impl Default for ModelLimit {
    fn default() -> Self {
        Self {
            context: 128_000,
            input: None,
            output: 8_192,
        }
    }
}

/// Capability flags advertised for a model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCapabilities {
    /// Supports function/tool calling.
    #[serde(default = "default_true")]
    pub toolcall: bool,
    /// Supports reasoning/thinking tokens.
    #[serde(default)]
    pub reasoning: bool,
    /// Supports image/file attachments.
    #[serde(default)]
    pub attachment: bool,
    /// Supported input modalities.
    #[serde(default = "default_text_modalities")]
    pub input: Vec<ProviderModality>,
    /// Supported output modalities.
    #[serde(default = "default_text_modalities")]
    pub output: Vec<ProviderModality>,
}

fn default_true() -> bool {
    true
}

fn default_text_modalities() -> Vec<ProviderModality> {
    vec![ProviderModality::Text]
}

impl Default for ModelCapabilities {
    fn default() -> Self {
        Self {
            toolcall: true,
            reasoning: false,
            attachment: true,
            input: vec![ProviderModality::Text],
            output: vec![ProviderModality::Text],
        }
    }
}

/// Wire-compatible model descriptor returned by `GET /api/model`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelInfo {
    /// Model ID within `provider_id`.
    pub id: String,
    /// Owning provider ID.
    #[serde(rename = "providerID")]
    pub provider_id: String,
    /// Human-readable model name.
    pub name: String,
    /// Wire protocol family (`openai-chat`, `openai-responses`, `anthropic`, `gemini`, `native-cli`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<ProviderProtocol>,
    /// Model category (`"chat"`, `"voice"`, `"image"`, etc.).
    #[serde(rename = "type", default = "default_chat_type")]
    pub model_type: String,
    /// Context and output token limits.
    #[serde(default)]
    pub limit: ModelLimit,
    /// Optional token cost breakdown.
    #[serde(default)]
    pub cost: ModelCost,
    /// Model capability flags.
    #[serde(default)]
    pub capabilities: ModelCapabilities,
    /// Optional supported variant slugs (`["low", "medium", "high"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variants: Vec<String>,
    /// Lifecycle status (`"active"`, `"beta"`, `"deprecated"`).
    #[serde(default = "default_active_status")]
    pub status: String,
    /// Optional per-model API base URL override.
    #[serde(rename = "baseURL", default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Optional explicit primary modality (`text`, `image`, `video`, `audio`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modality: Option<ProviderModality>,
}

fn default_chat_type() -> String {
    "chat".to_owned()
}

fn default_active_status() -> String {
    "active".to_owned()
}

/// Wire-compatible provider descriptor returned by `GET /api/provider` and `GET /api/provider/{id}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderInfo {
    /// Unique provider ID (`"pigutoken"`, `"openai"`, `"anthropic"`, `"google"`, `"deepseek"`, `"claude"`, `"codex"`, `"agy"`, etc.).
    pub id: String,
    /// Human-readable provider name.
    pub name: String,
    /// Source category (`"cloud"`, `"native-cli"`, `"custom"`).
    #[serde(default = "default_cloud_source")]
    pub source: String,
    /// Environment variable names checked for credentials.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    /// Base URL if applicable.
    #[serde(rename = "baseURL", skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Whether the provider is currently configured/detected and ready to execute.
    #[serde(default = "default_true")]
    pub available: bool,
    /// Optional resolved binary path for native CLI providers.
    #[serde(rename = "binaryPath", skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
    /// Models keyed by model ID.
    #[serde(default)]
    pub models: BTreeMap<String, ModelInfo>,
}

fn default_cloud_source() -> String {
    "cloud".to_owned()
}

/// Agent visibility/execution mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentMode {
    /// Primary interactive agent selectable in the composer.
    Primary,
    /// Delegated subagent invoked by primary agents.
    Subagent,
    /// Available both as primary and as subagent.
    All,
}

/// Wire-compatible agent definition returned by `GET /api/agent` and `GET /api/agent/{id}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentInfo {
    /// Unique agent identifier (e.g. `"pigu"`, `"build"`, `"plan"`, `"explore"`).
    pub id: String,
    /// Human-readable agent name.
    pub name: String,
    /// Short description of the agent's role.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Primary / Subagent / All mode.
    pub mode: AgentMode,
    /// Whether this agent is built into Pigu.
    #[serde(default = "default_true")]
    pub native: bool,
    /// Whether the agent is hidden from default picker lists.
    #[serde(default)]
    pub hidden: bool,
    /// Optional system prompt override or addendum.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Optional default model override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
    /// Optional sampling temperature.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    /// Maximum LLM steps per user prompt turn before requiring continuation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<u32>,
    /// Default permission ruleset applied by this agent.
    #[serde(default)]
    pub permissions: Vec<PermissionRule>,
    /// Extra provider-specific options.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, Value>,
}
