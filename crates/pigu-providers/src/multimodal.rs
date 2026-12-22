//! Cloud endpoint URL normalization, protocol auto-detection, and server-side audio transcription.

use pigu_schema::provider::{ProviderModality, ProviderProtocol};
use pigu_schema::voice::VoiceTranscribeResult;
use reqwest::multipart::{Form, Part};
use url::Url;

use crate::error::{ProviderError, ProviderResult};

/// Endpoint protocol family classification matching Pigu's multi-protocol routing table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointKind {
    /// Native Anthropic Messages API (`api.anthropic.com` or `.../anthropic(/v1)`).
    AnthropicNative,
    /// Native Google Gemini API (`generativelanguage.googleapis.com`).
    GeminiNative,
    /// Endpoints supporting only `OpenAI` Chat Completions (`openrouter.ai`, `api.deepseek.com`, etc.).
    OpenAiChatOnly,
    /// Official `OpenAI` API (`api.openai.com`, uses Responses API for GPT-5+/o-series/codex).
    OpenAiOfficial,
    /// Aggregators / proxies supporting multiple protocols (`PiguToken`, custom gateways).
    MultiProtocol,
}

fn default_base_path_for_host(host: &str) -> &'static str {
    if host == "generativelanguage.googleapis.com" {
        return "/v1beta";
    }
    if host.contains("dashscope") && host.ends_with("aliyuncs.com") {
        return "/compatible-mode/v1";
    }
    if host == "open.bigmodel.cn" || host == "api.z.ai" {
        return "/api/paas/v4";
    }
    if host.ends_with("volces.com") {
        return "/api/v3";
    }
    if host == "openrouter.ai" {
        return "/api/v1";
    }
    if host == "api.groq.com" {
        return "/openai/v1";
    }
    if host == "qianfan.baidubce.com" {
        return "/v2";
    }
    "/v1"
}

/// Normalizes a user-supplied provider base URL, stripping trailing endpoint suffixes (`/chat/completions`,
/// `/messages`, `/responses`, `/models`) and applying standard version prefixes.
#[must_use]
pub fn normalize_base_url(input: &str) -> String {
    let trimmed = input.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    let is_local = lower.starts_with("localhost")
        || lower.starts_with("127.0.0.1")
        || lower.starts_with("0.0.0.0");
    let with_scheme = if lower.starts_with("http://") || lower.starts_with("https://") {
        trimmed.to_owned()
    } else if is_local {
        format!("http://{trimmed}")
    } else {
        format!("https://{trimmed}")
    };

    let mut stripped = with_scheme;
    for suffix in [
        "/chat/completions",
        "/completions",
        "/messages",
        "/responses",
        "/models",
    ] {
        if stripped.to_ascii_lowercase().ends_with(suffix) {
            let new_len = stripped.len().saturating_sub(suffix.len());
            stripped.truncate(new_len);
            break;
        }
    }
    let stripped = stripped.trim_end_matches('/').to_owned();

    let Ok(mut parsed) = Url::parse(&stripped) else {
        return stripped;
    };
    let clean_path = parsed.path().trim_end_matches('/').to_owned();
    if clean_path.to_ascii_lowercase().ends_with("/anthropic") {
        parsed.set_path(&format!("{clean_path}/v1"));
        return parsed.to_string().trim_end_matches('/').to_owned();
    }
    if clean_path.is_empty() {
        let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
        parsed.set_path(default_base_path_for_host(&host));
        return parsed.to_string().trim_end_matches('/').to_owned();
    }
    stripped
}

/// Classifies the endpoint kind from its base URL.
#[must_use]
pub fn detect_endpoint_kind(base_url: Option<&str>) -> EndpointKind {
    let Some(raw) = base_url else {
        return EndpointKind::MultiProtocol;
    };
    let normalized = normalize_base_url(raw);
    let Ok(parsed) = Url::parse(&normalized) else {
        return EndpointKind::MultiProtocol;
    };
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    let path = parsed.path().trim_end_matches('/').to_ascii_lowercase();

    if host == "api.anthropic.com"
        || path.ends_with("/anthropic")
        || path.ends_with("/anthropic/v1")
    {
        return EndpointKind::AnthropicNative;
    }
    if host == "generativelanguage.googleapis.com" {
        return if path.contains("/openai") {
            EndpointKind::OpenAiChatOnly
        } else {
            EndpointKind::GeminiNative
        };
    }
    if host == "api.openai.com" {
        return EndpointKind::OpenAiOfficial;
    }
    let chat_only_hosts = [
        "openrouter.ai",
        "api.deepseek.com",
        "api.moonshot.cn",
        "api.moonshot.ai",
        "api.minimaxi.com",
        "api.minimax.io",
        "api.minimax.chat",
        "api.x.ai",
        "api.groq.com",
        "api.together.xyz",
        "api.together.ai",
        "api.fireworks.ai",
        "integrate.api.nvidia.com",
        "api.cerebras.ai",
        "api.mistral.ai",
        "qianfan.baidubce.com",
        "api.stepfun.com",
        "api.baichuan-ai.com",
        "api.lingyiwanwu.com",
        "open.bigmodel.cn",
        "api.z.ai",
        "models.inference.ai.azure.com",
        "models.github.ai",
    ];
    if chat_only_hosts.contains(&host.as_str())
        || host.ends_with(".deepseek.com")
        || host.ends_with("siliconflow.cn")
        || host.ends_with("siliconflow.com")
        || host.ends_with("volces.com")
        || (host.contains("dashscope") && host.ends_with("aliyuncs.com"))
    {
        return EndpointKind::OpenAiChatOnly;
    }
    EndpointKind::MultiProtocol
}

/// Classifies a model ID's primary modality.
#[must_use]
pub fn detect_model_modality(model_id: &str) -> ProviderModality {
    let lower = model_id.to_ascii_lowercase();
    if [
        "video", "sora", "veo", "kling", "seedance", "runway", "luma",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
    {
        return ProviderModality::Video;
    }
    if [
        "gpt-image",
        "imagen",
        "dall-e",
        "flux",
        "midjourney",
        "stable-diffusion",
        "sdxl",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
        || (lower.contains("gemini") && lower.contains("image"))
    {
        return ProviderModality::Image;
    }
    if [
        "whisper",
        "tts",
        "audio",
        "speech",
        "transcribe",
        "cosyvoice",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
    {
        return ProviderModality::Audio;
    }
    ProviderModality::Text
}

fn is_openai_responses_model(model_id: &str) -> bool {
    if detect_model_modality(model_id) != ProviderModality::Text {
        return false;
    }
    let lower = model_id.to_ascii_lowercase();
    let tail = lower.rsplit('/').next().unwrap_or(&lower);
    tail.starts_with("gpt-5")
        || tail.starts_with("gpt-6")
        || tail.starts_with("o1")
        || tail.starts_with("o3")
        || tail.starts_with("o4")
        || lower.contains("codex")
}

/// Auto-detects the best wire protocol for `(model_id, base_url)`.
#[must_use]
pub fn detect_model_protocol(model_id: &str, base_url: Option<&str>) -> ProviderProtocol {
    match detect_endpoint_kind(base_url) {
        EndpointKind::AnthropicNative => ProviderProtocol::Anthropic,
        EndpointKind::GeminiNative => ProviderProtocol::Gemini,
        EndpointKind::OpenAiChatOnly => ProviderProtocol::OpenAiChat,
        EndpointKind::OpenAiOfficial => {
            if is_openai_responses_model(model_id) {
                ProviderProtocol::OpenAiResponses
            } else {
                ProviderProtocol::OpenAiChat
            }
        }
        EndpointKind::MultiProtocol => {
            let lower = model_id.to_ascii_lowercase();
            if model_id.contains('/') && !lower.starts_with("models/") {
                return ProviderProtocol::OpenAiChat;
            }
            if lower.contains("gemini") {
                return ProviderProtocol::Gemini;
            }
            if lower.contains("claude") {
                return ProviderProtocol::Anthropic;
            }
            if is_openai_responses_model(model_id) {
                return ProviderProtocol::OpenAiResponses;
            }
            ProviderProtocol::OpenAiChat
        }
    }
}

/// Adjusts `/v1` vs `/v1beta` suffix on a normalized base URL for a specific protocol.
#[must_use]
pub fn protocol_base_url(base_url: &str, protocol: ProviderProtocol) -> String {
    let normalized = normalize_base_url(base_url);
    if normalized.is_empty() {
        return normalized;
    }
    let lower = normalized.to_ascii_lowercase();
    if protocol == ProviderProtocol::Gemini {
        if lower.ends_with("/v1") && !lower.ends_with("/anthropic/v1") {
            let prefix = &normalized[..normalized.len().saturating_sub(3)];
            return format!("{prefix}/v1beta");
        }
        return normalized;
    }
    if lower.ends_with("/v1beta") {
        let prefix = &normalized[..normalized.len().saturating_sub(7)];
        return format!("{prefix}/v1");
    }
    normalized
}

/// Parameters for [`transcribe_audio`].
#[derive(Debug, Clone)]
pub struct TranscribeRequest<'a> {
    /// Base URL of the `OpenAI`-compatible provider endpoint.
    pub base_url: &'a str,
    /// Bearer API key (may be empty for local servers).
    pub api_key: &'a str,
    /// Transcription model identifier (e.g. `"whisper-1"`).
    pub model_id: &'a str,
    /// Uploaded audio filename.
    pub filename: &'a str,
    /// Uploaded audio MIME type (e.g. `"audio/webm"`).
    pub mime_type: &'a str,
    /// Raw audio bytes.
    pub audio_bytes: Vec<u8>,
    /// Optional BCP-47 language hint.
    pub language: Option<&'a str>,
}

/// Transcribes raw audio bytes via an `OpenAI`-compatible `POST /v1/audio/transcriptions` endpoint.
pub async fn transcribe_audio(
    client: &reqwest::Client,
    request: TranscribeRequest<'_>,
) -> ProviderResult<VoiceTranscribeResult> {
    let normalized = protocol_base_url(request.base_url, ProviderProtocol::OpenAiChat);
    let url = format!("{normalized}/audio/transcriptions");

    let file_part = Part::bytes(request.audio_bytes)
        .file_name(request.filename.to_owned())
        .mime_str(request.mime_type)
        .map_err(|e| {
            ProviderError::Parse(format!("invalid audio mime `{}`: {e}", request.mime_type))
        })?;

    let mut form = Form::new()
        .text("model", request.model_id.to_owned())
        .part("file", file_part);
    if let Some(lang) = request.language
        && !lang.trim().is_empty()
    {
        form = form.text("language", lang.trim().to_owned());
    }

    let mut req = client.post(url).multipart(form);
    if !request.api_key.trim().is_empty() {
        req = req.bearer_auth(request.api_key.trim());
    }
    let resp = req.send().await?;
    let status = resp.status();
    if !status.is_success() {
        let retry_after_ms = crate::sse::parse_retry_after_ms(resp.headers());
        let should_retry = crate::sse::parse_should_retry(resp.headers());
        let body = resp.text().await.unwrap_or_default();
        return Err(ProviderError::HttpStatus {
            provider_id: "voice".to_owned(),
            status: status.as_u16(),
            body,
            retry_after_ms,
            should_retry,
        });
    }
    let json: serde_json::Value = resp.json().await?;
    let text = json
        .get("text")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let detected_lang = json
        .get("language")
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned);
    Ok(VoiceTranscribeResult {
        text,
        language: detected_lang,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_protocols_across_official_and_multi_protocol_endpoints() {
        assert_eq!(
            detect_model_protocol("claude-sonnet-4-6", Some("https://api.anthropic.com")),
            ProviderProtocol::Anthropic
        );
        assert_eq!(
            detect_model_protocol(
                "gemini-2.5-pro",
                Some("https://generativelanguage.googleapis.com")
            ),
            ProviderProtocol::Gemini
        );
        assert_eq!(
            detect_model_protocol("gpt-5.4", Some("https://api.openai.com/v1")),
            ProviderProtocol::OpenAiResponses
        );
        assert_eq!(
            detect_model_protocol("deepseek-reasoner", Some("https://api.deepseek.com")),
            ProviderProtocol::OpenAiChat
        );
        assert_eq!(
            detect_model_protocol("claude-sonnet-4-6", Some("https://api.pigutoken.com/v1")),
            ProviderProtocol::Anthropic
        );
        assert_eq!(
            protocol_base_url("https://api.pigutoken.com/v1", ProviderProtocol::Gemini),
            "https://api.pigutoken.com/v1beta"
        );
    }
}
