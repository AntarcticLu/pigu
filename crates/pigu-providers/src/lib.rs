//! Pure Rust LLM provider layer supporting Pigu's 4 cloud streaming protocols
//! (`openai-chat`, `openai-responses`, `anthropic`, `gemini`), multimodal voice transcription,
//! and all 9 native CLI agent engines (`claude`, `codex`, `agy`, `deepseek-harness`, `cursor`,
//! `pi`, `grok`, `workbuddy`, `opencode`).

pub mod anthropic;
pub mod error;
pub mod gemini;
pub mod multimodal;
pub mod native_cli;
pub mod openai_chat;
pub mod openai_responses;
pub mod proxy;
pub mod registry;
pub mod sse;
pub mod types;

pub use error::{ProviderError, ProviderResult};
pub use native_cli::{NativeCompactionResult, run_native_compact, supports_native_slash_command};
pub use registry::{
    CloudEndpointConfig, DiscoveredModel, ProviderRegistry, derive_provider_id,
    derive_provider_name, fallback_models_for_endpoint, fetch_remote_models,
    refresh_agy_models_cache, refresh_local_cli_api_models_cache, strip_jsonc,
};
pub use types::{
    AssistantMessageBlock, ChatMessage, ChatRequest, LlmProvider, NativeCliContext,
    NativeMcpBridgeConfig, StreamChunk, ToolDefinition, UserContentPart, parse_image_data_uri,
};
