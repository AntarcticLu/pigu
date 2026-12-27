//! Cloud endpoint URL normalization, protocol auto-detection, and server-side audio transcription.

use std::collections::BTreeMap;
use std::path::Path;

use pigu_schema::provider::{ModelLimit, ProviderModality, ProviderProtocol};
use pigu_schema::voice::VoiceTranscribeResult;
use reqwest::multipart::{Form, Part};
use serde_json::{Value, json};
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

/// Returns `true` for embedding/rerank/moderation/legacy-completion utility models that should not appear in chat pickers.
#[must_use]
pub fn is_non_chat_utility_model(model_id: &str) -> bool {
    let lower = model_id.trim().to_ascii_lowercase();
    let short = lower.rsplit('/').next().unwrap_or(&lower);
    [
        "embedding",
        "embed-",
        "-embed",
        "text-embedding",
        "rerank",
        "bge-",
        "moderation",
        "omni-moderation",
        "babbage-002",
        "davinci-002",
        "text-davinci",
        "text-curie",
        "text-babbage",
        "text-ada",
    ]
    .iter()
    .any(|kw| short.contains(kw))
}

/// Classifies a model ID's primary modality.
#[must_use]
pub fn detect_model_modality(model_id: &str) -> ProviderModality {
    let lower = model_id.to_ascii_lowercase();
    if [
        "video",
        "sora",
        "veo",
        "kling",
        "seedance",
        "runway",
        "luma",
        "wan-",
        "wanx-video",
        "hailuo",
        "pika",
        "cogvideo",
        "hunyuan-video",
        "vidu",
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
        "grok-imagine-image",
        "ideogram",
        "recraft",
        "kolors",
        "wanx",
        "seedream",
        "qwen-image",
        "banana",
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
        "fish-speech",
        "elevenlabs",
        "minimax-speech",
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
    if lower.contains("codex") {
        return true;
    }
    if let Some(rest) = tail.strip_prefix("gpt-")
        && let Some(first) = rest.chars().next()
        && first.is_ascii_digit()
    {
        let major_digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(major) = major_digits.parse::<u32>()
            && major >= 5
        {
            return true;
        }
    }
    for prefix in ["o1", "o3", "o4"] {
        if let Some(rest) = tail.strip_prefix(prefix)
            && (rest.is_empty()
                || rest.starts_with('-')
                || rest.starts_with('.')
                || rest.starts_with('_'))
        {
            return true;
        }
    }
    false
}

/// Infers selectable thinking/reasoning effort variants for a cloud or gateway model ID,
/// mirroring `packages/core/src/plugin/provider/pigu.ts:inferModelReasoningEfforts`.
#[must_use]
pub fn infer_model_reasoning_efforts(raw_model_id: &str) -> Vec<String> {
    let normalized = raw_model_id.trim().to_ascii_lowercase();
    let normalized = normalized.strip_prefix("models/").unwrap_or(&normalized);
    if normalized.is_empty() || detect_model_modality(normalized) != ProviderModality::Text {
        return Vec::new();
    }
    let short = normalized.rsplit('/').next().unwrap_or(normalized);

    // Fixed-tier endpoints (e.g. gemini-3.5-flash-high, gemini-3.8-flash-tiered) bake effort in ID.
    if [
        "-none", "-minimal", "-low", "-medium", "-high", "-xhigh", "-max", "-tiered",
    ]
    .iter()
    .any(|suffix| short.ends_with(suffix))
    {
        return Vec::new();
    }

    let to_vec = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();

    if is_openai_responses_model(short) {
        if ["o1", "o3", "o4"].iter().any(|p| {
            short.strip_prefix(p).is_some_and(|r| {
                r.is_empty() || r.starts_with('-') || r.starts_with('.') || r.starts_with('_')
            })
        }) {
            return to_vec(&["low", "medium", "high"]);
        }
        return to_vec(&["low", "medium", "high", "xhigh"]);
    }

    if short.contains("claude") {
        if short.contains("opus-4.6")
            || short.contains("opus-4-6")
            || short.contains("sonnet-4.6")
            || short.contains("sonnet-4-6")
        {
            return to_vec(&["low", "medium", "high", "max"]);
        }
        if is_claude_next_gen_adaptive(short) {
            return to_vec(&["low", "medium", "high", "xhigh", "max"]);
        }
        if short.contains("3.7")
            || short.contains("3-7")
            || short.contains("opus-4")
            || short.contains("sonnet-4")
            || short.contains("haiku-4")
        {
            return to_vec(&["high", "max"]);
        }
        return Vec::new();
    }

    if let Some(rest) = short.strip_prefix("gemini-")
        && (rest.starts_with("2.5")
            || rest.starts_with("2-5")
            || rest
                .chars()
                .next()
                .is_some_and(|c| ('3'..='9').contains(&c)))
    {
        return to_vec(&["low", "medium", "high"]);
    }

    if short.contains("deepseek-r1")
        || short.contains("deepseek-reasoner")
        || short.contains("deepseek-v4")
        || short.contains("deepseek-v3.2")
        || short.contains("deepseek-v3-2")
    {
        return to_vec(&["low", "high", "max"]);
    }

    if short.contains("glm-")
        && !short.contains("flash")
        && let Some(pos) = short.find("glm-")
    {
        let rest = &short[pos + 4..];
        if rest.starts_with(['5', '6', '7', '8', '9'])
            || rest.starts_with("4.5")
            || rest.starts_with("4.6")
            || rest.starts_with("4.7")
            || rest.starts_with("4.8")
            || rest.starts_with("4.9")
        {
            return to_vec(&["low", "high", "max"]);
        }
    }

    if short.contains("kimi-k")
        && let Some(pos) = short.find("kimi-k")
        && short[pos + 6..]
            .chars()
            .next()
            .is_some_and(|c| ('3'..='9').contains(&c))
    {
        return to_vec(&["low", "high", "max"]);
    }

    if let Some(rest) = short.strip_prefix("grok-") {
        if rest.starts_with(['4', '5', '6', '7', '8', '9']) {
            return to_vec(&["low", "medium", "high", "xhigh"]);
        }
        if rest.starts_with("3-mini") {
            return to_vec(&["low", "high"]);
        }
    }

    if short.contains("qwen3") || short.contains("qwq") {
        return to_vec(&["low", "medium", "xhigh"]);
    }

    Vec::new()
}

fn is_claude_next_gen_adaptive(short_lower: &str) -> bool {
    for fam in ["opus-", "sonnet-", "fable-", "mythos-"] {
        if let Some(pos) = short_lower.find(fam) {
            let rest = &short_lower[pos + fam.len()..];
            if rest.starts_with(['5', '6', '7', '8', '9'])
                || rest.starts_with("4.7")
                || rest.starts_with("4-7")
                || rest.starts_with("4.8")
                || rest.starts_with("4-8")
                || rest.starts_with("4.9")
                || rest.starts_with("4-9")
            {
                return true;
            }
        }
    }
    false
}

/// Returns `true` when an `OpenAI`-compatible chat model expects `reasoning_content` replayed on assistant turns.
#[must_use]
pub fn model_needs_reasoning_content(model_id: &str) -> bool {
    let lower = model_id.trim().to_ascii_lowercase();
    let short = lower.rsplit('/').next().unwrap_or(&lower);
    short.starts_with("deepseek-r1")
        || short.starts_with("deepseek-reasoner")
        || short.starts_with("deepseek-v3.2")
        || short.starts_with("deepseek-v4")
        || short.starts_with("deepseek-v5")
        || short.starts_with("kimi-k2.5")
        || short.starts_with("kimi-k2.6")
        || short.starts_with("kimi-k3")
        || short.starts_with("kimi-k4")
        || (short.starts_with("kimi-") && short.contains("thinking"))
        || short.starts_with("qwq")
}

/// Returns `true` when official `OpenAI` Chat Completions requires `max_completion_tokens` instead of `max_tokens`.
#[must_use]
pub fn model_uses_max_completion_tokens(model_id: &str, base_url: &str) -> bool {
    if detect_endpoint_kind(Some(base_url)) != EndpointKind::OpenAiOfficial {
        return false;
    }
    is_openai_responses_model(model_id)
}

/// Resolves sensible context/output token limits when config omits explicit limits.
#[must_use]
pub fn resolve_model_limit(
    model_id: &str,
    protocol: ProviderProtocol,
    explicit_context: Option<u64>,
    explicit_output: Option<u64>,
) -> ModelLimit {
    let lower = model_id.trim().to_ascii_lowercase();
    let short = lower.rsplit('/').next().unwrap_or(&lower);
    let (default_ctx, default_in, default_out) = if short.contains("gemini") {
        (1_000_000, None, 65_536)
    } else if short.contains("claude") {
        (200_000, None, 32_000)
    } else if is_openai_responses_model(short) || protocol == ProviderProtocol::OpenAiResponses {
        (400_000, Some(272_000), 128_000)
    } else if short.contains("deepseek")
        || short.contains("kimi")
        || short.contains("glm")
        || short.contains("qwen")
    {
        (128_000, None, 16_384)
    } else {
        (200_000, None, 16_384)
    };
    ModelLimit {
        context: explicit_context.unwrap_or(default_ctx),
        input: if explicit_context.is_some() {
            None
        } else {
            default_in
        },
        output: explicit_output.unwrap_or(default_out),
    }
}

/// Resolves supported input modalities for chat models (mirroring `resolveChatInputModalities`).
#[must_use]
pub fn resolve_chat_input_modalities(
    model_id: &str,
    protocol: ProviderProtocol,
) -> Vec<ProviderModality> {
    let lower = model_id.to_ascii_lowercase();
    if protocol == ProviderProtocol::Gemini || lower.contains("gemini") {
        return vec![
            ProviderModality::Text,
            ProviderModality::Image,
            ProviderModality::Audio,
            ProviderModality::Video,
            ProviderModality::Pdf,
        ];
    }
    if protocol == ProviderProtocol::Anthropic
        || lower.contains("claude")
        || protocol == ProviderProtocol::OpenAiResponses
        || lower.contains("gpt-")
    {
        return vec![
            ProviderModality::Text,
            ProviderModality::Image,
            ProviderModality::Pdf,
        ];
    }
    vec![ProviderModality::Text, ProviderModality::Image]
}

/// Sanitizes a JSON Schema object for strict provider tool-calling validators (especially Gemini).
#[must_use]
pub fn sanitize_tool_schema(schema: &Value, protocol: ProviderProtocol) -> Value {
    let mut normalized = sanitize_schema_node(schema, protocol, 0);
    if let Value::Object(ref mut map) = normalized {
        map.entry("type".to_owned())
            .or_insert_with(|| Value::String("object".to_owned()));
        if map.get("type").and_then(Value::as_str) == Some("object") {
            map.entry("properties".to_owned())
                .or_insert_with(|| json!({}));
        }
    } else {
        normalized = json!({ "type": "object", "properties": {} });
    }
    normalized
}

fn sanitize_schema_node(node: &Value, protocol: ProviderProtocol, depth: usize) -> Value {
    if depth > 12 {
        return json!({ "type": "object" });
    }
    match node {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if matches!(k.as_str(), "$schema" | "$id" | "$defs" | "definitions") {
                    continue;
                }
                if protocol == ProviderProtocol::Gemini
                    && matches!(k.as_str(), "additionalProperties" | "default" | "examples")
                {
                    continue;
                }
                if k == "properties"
                    && let Value::Object(props) = v
                {
                    let mut clean_props = serde_json::Map::new();
                    for (pk, pv) in props {
                        clean_props
                            .insert(pk.clone(), sanitize_schema_node(pv, protocol, depth + 1));
                    }
                    out.insert(k.clone(), Value::Object(clean_props));
                    continue;
                }
                if k == "items" {
                    if let Value::Array(arr) = v {
                        let first = arr.first().map_or_else(
                            || json!({ "type": "string" }),
                            |item| sanitize_schema_node(item, protocol, depth + 1),
                        );
                        out.insert(k.clone(), first);
                    } else {
                        out.insert(k.clone(), sanitize_schema_node(v, protocol, depth + 1));
                    }
                    continue;
                }
                if matches!(k.as_str(), "anyOf" | "oneOf" | "allOf")
                    && let Value::Array(arr) = v
                {
                    let cleaned: Vec<Value> = arr
                        .iter()
                        .map(|item| sanitize_schema_node(item, protocol, depth + 1))
                        .collect();
                    out.insert(k.clone(), Value::Array(cleaned));
                    continue;
                }
                out.insert(k.clone(), v.clone());
            }
            if let (Some(Value::Object(props)), Some(Value::Array(req))) =
                (out.get("properties").cloned(), out.get("required").cloned())
            {
                let filtered: Vec<Value> = req
                    .into_iter()
                    .filter(|r| r.as_str().is_some_and(|name| props.contains_key(name)))
                    .collect();
                if filtered.is_empty() {
                    out.remove("required");
                } else {
                    out.insert("required".to_owned(), Value::Array(filtered));
                }
            }
            if out.contains_key("enum") && !out.contains_key("type") {
                out.insert("type".to_owned(), Value::String("string".to_owned()));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Parses a protocol string (`"openai-chat"`, `"openai-responses"`, `"anthropic"`, `"gemini"`,
/// or legacy TS package names like `"@opencode/ai/providers/anthropic-compatible"`).
#[must_use]
pub fn parse_protocol_str(raw: &str) -> Option<ProviderProtocol> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower == "anthropic" || lower.contains("anthropic") {
        return Some(ProviderProtocol::Anthropic);
    }
    if lower == "gemini" || lower.contains("google") {
        return Some(ProviderProtocol::Gemini);
    }
    if lower == "openai-responses" || lower.contains("responses") {
        return Some(ProviderProtocol::OpenAiResponses);
    }
    if lower == "openai-chat" || lower.contains("openai-compatible") || lower == "openai" {
        return Some(ProviderProtocol::OpenAiChat);
    }
    None
}

/// Reads per-model protocol overrides from `<config_dir>/pigu-model-protocols.json`.
#[must_use]
pub fn read_protocol_overrides(config_dir: &Path) -> BTreeMap<String, ProviderProtocol> {
    let path = config_dir.join("pigu-model-protocols.json");
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return BTreeMap::new();
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&raw) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for (k, v) in map {
        if let Some(proto) = v.as_str().and_then(parse_protocol_str) {
            out.insert(k, proto);
        }
    }
    out
}

/// Persists (or clears when `protocol` is `None`) a per-model protocol override in `pigu-model-protocols.json`.
pub fn write_protocol_override(
    config_dir: &Path,
    key: &str,
    protocol: Option<ProviderProtocol>,
) -> std::io::Result<()> {
    let path = config_dir.join("pigu-model-protocols.json");
    let mut map = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Map<String, Value>>(&raw).ok())
        .unwrap_or_default();
    match protocol {
        Some(proto) => {
            map.insert(key.to_owned(), Value::String(proto.as_str().to_owned()));
        }
        None => {
            map.remove(key);
        }
    }
    std::fs::create_dir_all(config_dir)?;
    let serialized =
        serde_json::to_string_pretty(&Value::Object(map)).unwrap_or_else(|_| "{}".to_owned());
    std::fs::write(path, serialized)
}

/// Persists a per-model modality override or modality default in `<config_dir>/pigu-multimodal.json`.
pub fn write_multimodal_setting(
    config_dir: &Path,
    action: &str,
    key: &str,
    value: Option<&str>,
) -> std::io::Result<()> {
    let path = config_dir.join("pigu-multimodal.json");
    let mut doc = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({ "overrides": {}, "userDefaults": {} }));

    let section = if action == "set-modality-default" {
        "userDefaults"
    } else {
        "overrides"
    };
    if let Some(root) = doc.as_object_mut() {
        let map = root.entry(section.to_owned()).or_insert_with(|| json!({}));
        if let Some(obj) = map.as_object_mut() {
            match value.map(str::trim).filter(|s| !s.is_empty()) {
                Some(val) => {
                    obj.insert(key.to_owned(), Value::String(val.to_owned()));
                }
                None => {
                    obj.remove(key);
                }
            }
        }
    }
    std::fs::create_dir_all(config_dir)?;
    let serialized = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_owned());
    std::fs::write(path, serialized)
}

/// Reads per-model modality overrides from `<config_dir>/pigu-multimodal.json`.
#[must_use]
pub fn read_multimodal_overrides(config_dir: &Path) -> BTreeMap<String, ProviderModality> {
    let path = config_dir.join("pigu-multimodal.json");
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return BTreeMap::new();
    };
    let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
        return BTreeMap::new();
    };
    let Some(overrides) = doc.get("overrides").and_then(Value::as_object) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for (k, v) in overrides {
        if let Some(m) = v
            .as_str()
            .and_then(|s| match s.trim().to_ascii_lowercase().as_str() {
                "text" | "chat" => Some(ProviderModality::Text),
                "image" => Some(ProviderModality::Image),
                "video" => Some(ProviderModality::Video),
                "audio" => Some(ProviderModality::Audio),
                "pdf" => Some(ProviderModality::Pdf),
                _ => None,
            })
        {
            out.insert(k.clone(), m);
        }
    }
    out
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
