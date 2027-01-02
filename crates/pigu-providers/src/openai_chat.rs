//! `OpenAI` Chat Completions streaming protocol (`/v1/chat/completions`).
//!
//! Covers `PiguToken`, `OpenAI`, `DeepSeek`, `OpenRouter`, `Ollama`, `Groq`, `DashScope`,
//! `SiliconFlow`, and custom `OpenAI`-compatible endpoints.

use std::collections::BTreeMap;

use async_trait::async_trait;
use pigu_schema::provider::ProviderProtocol;
use pigu_schema::session::{ResponseFormat, TokenCacheUsage, TokenUsage};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::error::{ProviderError, ProviderResult};
use crate::multimodal::{
    EndpointKind, detect_endpoint_kind, model_needs_reasoning_content,
    model_uses_max_completion_tokens, protocol_base_url, sanitize_tool_schema,
};
use crate::sse::{
    SseParser, next_stream_chunk, parse_retry_after_ms, parse_should_retry, stream_idle_timeout,
};
use crate::types::{
    AssistantMessageBlock, ChatMessage, ChatRequest, LlmProvider, StreamChunk, UserContentPart,
};

/// `OpenAI` Chat Completions HTTP SSE client.
#[derive(Debug, Clone)]
pub struct OpenAiChatProvider {
    provider_id: String,
    base_url: String,
    api_key: String,
    extra_headers: BTreeMap<String, String>,
    client: reqwest::Client,
}

impl OpenAiChatProvider {
    /// Creates a new `OpenAI` Chat Completions provider client.
    #[must_use]
    pub fn new(
        provider_id: impl Into<String>,
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        extra_headers: BTreeMap<String, String>,
        client: reqwest::Client,
    ) -> Self {
        Self {
            provider_id: provider_id.into(),
            base_url: protocol_base_url(&base_url.into(), ProviderProtocol::OpenAiChat),
            api_key: api_key.into(),
            extra_headers,
            client,
        }
    }
}

#[derive(Default)]
struct PendingToolCall {
    id: String,
    name: String,
    arguments_raw: String,
}

fn build_chat_body(request: &ChatRequest, base_url: &str) -> Value {
    let mut messages = Vec::new();
    let system_joined = request
        .system
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    if !system_joined.is_empty() {
        messages.push(json!({ "role": "system", "content": system_joined }));
    }

    let replay_reasoning = model_needs_reasoning_content(&request.model.id);

    for msg in &request.messages {
        match msg {
            ChatMessage::User(parts) => {
                let has_media = parts.iter().any(|p| {
                    matches!(
                        p,
                        UserContentPart::ImageBase64 { .. } | UserContentPart::FileBase64 { .. }
                    )
                });
                if has_media {
                    let arr = parts
                        .iter()
                        .map(|part| match part {
                            UserContentPart::Text(t) => json!({ "type": "text", "text": t }),
                            UserContentPart::ImageBase64 { mime, data } => json!({
                                "type": "image_url",
                                "image_url": { "url": format!("data:{mime};base64,{data}") }
                            }),
                            UserContentPart::FileBase64 { mime, data, name } => json!({
                                "type": "file",
                                "file": {
                                    "filename": name.as_deref().unwrap_or("attachment"),
                                    "file_data": format!("data:{mime};base64,{data}")
                                }
                            }),
                        })
                        .collect::<Vec<_>>();
                    messages.push(json!({ "role": "user", "content": arr }));
                } else {
                    let combined = parts
                        .iter()
                        .filter_map(|p| match p {
                            UserContentPart::Text(t) => Some(t.as_str()),
                            UserContentPart::ImageBase64 { .. }
                            | UserContentPart::FileBase64 { .. } => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    messages.push(json!({ "role": "user", "content": combined }));
                }
            }
            ChatMessage::Assistant(blocks) => {
                let mut text_parts = Vec::new();
                let mut reasoning_parts = Vec::new();
                let mut tool_calls = Vec::new();
                for block in blocks {
                    match block {
                        AssistantMessageBlock::Text(t) => text_parts.push(t.as_str()),
                        AssistantMessageBlock::Reasoning(r) => {
                            if !r.is_empty() {
                                reasoning_parts.push(r.as_str());
                            }
                        }
                        AssistantMessageBlock::ReasoningNative { text, .. } => {
                            if !text.is_empty() {
                                reasoning_parts.push(text.as_str());
                            }
                        }
                        AssistantMessageBlock::ToolCall {
                            id,
                            name,
                            arguments,
                        } => {
                            let arg_str = serde_json::to_string(arguments)
                                .unwrap_or_else(|_| "{}".to_owned());
                            tool_calls.push(json!({
                                "id": id,
                                "type": "function",
                                "function": {
                                    "name": name,
                                    "arguments": arg_str
                                }
                            }));
                        }
                    }
                }
                let mut obj = serde_json::Map::new();
                obj.insert("role".to_owned(), Value::String("assistant".to_owned()));
                let text = text_parts.join("");
                if !text.is_empty() || tool_calls.is_empty() {
                    obj.insert("content".to_owned(), Value::String(text));
                }
                if replay_reasoning && !reasoning_parts.is_empty() {
                    obj.insert(
                        "reasoning_content".to_owned(),
                        Value::String(reasoning_parts.join("")),
                    );
                }
                if !tool_calls.is_empty() {
                    obj.insert("tool_calls".to_owned(), Value::Array(tool_calls));
                }
                messages.push(Value::Object(obj));
            }
            ChatMessage::ToolResult {
                tool_call_id,
                name,
                content,
                ..
            } => {
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": tool_call_id,
                    "name": name,
                    "content": content,
                }));
            }
        }
    }

    let mut body = serde_json::Map::new();
    body.insert("model".to_owned(), Value::String(request.model.id.clone()));
    body.insert("messages".to_owned(), Value::Array(messages));
    body.insert("stream".to_owned(), Value::Bool(true));
    body.insert(
        "stream_options".to_owned(),
        json!({ "include_usage": true }),
    );
    if let Some(max_tokens) = request.max_tokens {
        let key = if model_uses_max_completion_tokens(&request.model.id, base_url) {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        body.insert(key.to_owned(), Value::from(max_tokens));
    }
    if let Some(temp) = request.temperature {
        body.insert("temperature".to_owned(), Value::from(temp));
    }
    if let Some(ref fmt) = request.response_format {
        match fmt {
            ResponseFormat::Text => {}
            ResponseFormat::JsonObject => {
                body.insert(
                    "response_format".to_owned(),
                    json!({ "type": "json_object" }),
                );
            }
            ResponseFormat::JsonSchema {
                name,
                description,
                schema,
                strict,
            } => {
                let mut js = json!({
                    "name": name,
                    "schema": schema,
                    "strict": strict.unwrap_or(true),
                });
                if let Some(desc) = description.as_deref().filter(|s| !s.trim().is_empty())
                    && let Some(map) = js.as_object_mut()
                {
                    map.insert("description".to_owned(), Value::String(desc.to_owned()));
                }
                body.insert(
                    "response_format".to_owned(),
                    json!({
                        "type": "json_schema",
                        "json_schema": js,
                    }),
                );
            }
        }
    }
    if let Some(variant) = request
        .model
        .variant
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("default"))
    {
        apply_chat_thinking_variant(&mut body, &request.model.id, variant);
    }
    if detect_endpoint_kind(Some(base_url)) == EndpointKind::OpenAiOfficial
        && !request.session_id.is_empty()
    {
        body.insert(
            "prompt_cache_key".to_owned(),
            Value::String(request.session_id.clone()),
        );
    }
    if !request.tools.is_empty() {
        let tools = request
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": sanitize_tool_schema(&t.parameters, ProviderProtocol::OpenAiChat),
                    }
                })
            })
            .collect::<Vec<_>>();
        body.insert("tools".to_owned(), Value::Array(tools));
    }
    Value::Object(body)
}

fn apply_chat_thinking_variant(
    body: &mut serde_json::Map<String, Value>,
    model_id: &str,
    variant: &str,
) {
    let lower_model = model_id.to_ascii_lowercase();
    let lower_var = variant.to_ascii_lowercase();
    let is_deepseek_or_glm = lower_model.contains("deepseek")
        || lower_model.contains("glm-")
        || lower_model.contains("kimi");
    if lower_var == "none" {
        if is_deepseek_or_glm {
            body.insert("thinking".to_owned(), json!({ "type": "disabled" }));
        } else {
            body.insert(
                "reasoning_effort".to_owned(),
                Value::String("none".to_owned()),
            );
        }
        return;
    }
    if matches!(
        lower_var.as_str(),
        "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
    ) {
        body.insert("reasoning_effort".to_owned(), Value::String(lower_var));
        if is_deepseek_or_glm {
            body.insert("thinking".to_owned(), json!({ "type": "enabled" }));
        }
    }
}

#[async_trait]
impl LlmProvider for OpenAiChatProvider {
    async fn stream(
        &self,
        request: ChatRequest,
        tx: mpsc::Sender<ProviderResult<StreamChunk>>,
        cancel: CancellationToken,
    ) -> ProviderResult<()> {
        let url = format!("{}/chat/completions", self.base_url);
        let body = build_chat_body(&request, &self.base_url);

        let mut builder = self.client.post(&url).json(&body);
        if !self.api_key.trim().is_empty() {
            builder = builder.bearer_auth(self.api_key.trim());
        }
        for (k, v) in &self.extra_headers {
            builder = builder.header(k, v);
        }

        let resp = tokio::select! {
            () = cancel.cancelled() => return Err(ProviderError::Cancelled),
            res = builder.send() => res?,
        };

        let status = resp.status();
        if !status.is_success() {
            let retry_after_ms = parse_retry_after_ms(resp.headers());
            let should_retry = parse_should_retry(resp.headers());
            let err_body = resp.text().await.unwrap_or_default();
            return Err(ProviderError::HttpStatus {
                provider_id: self.provider_id.clone(),
                status: status.as_u16(),
                body: err_body,
                retry_after_ms,
                should_retry,
            });
        }

        let mut parser = SseParser::new();
        let mut tool_calls: BTreeMap<usize, PendingToolCall> = BTreeMap::new();
        let mut finish_reason: Option<String> = None;
        let mut byte_stream = resp.bytes_stream();
        let idle_timeout = stream_idle_timeout();

        'stream: while let Some(bytes) =
            next_stream_chunk(&mut byte_stream, &cancel, &self.provider_id, idle_timeout).await?
        {
            for frame in parser.push(&bytes) {
                if handle_chat_frame(
                    &self.provider_id,
                    &frame.data,
                    &mut tool_calls,
                    &mut finish_reason,
                    &tx,
                )
                .await?
                {
                    break 'stream;
                }
            }
        }
        for frame in parser.finish() {
            if handle_chat_frame(
                &self.provider_id,
                &frame.data,
                &mut tool_calls,
                &mut finish_reason,
                &tx,
            )
            .await?
            {
                break;
            }
        }

        // Emit accumulated tool calls in deterministic index order.
        let had_tools = !tool_calls.is_empty();
        for (idx, pending) in tool_calls {
            let id = if pending.id.is_empty() {
                format!("call_{idx}")
            } else {
                pending.id
            };
            let arguments = if pending.arguments_raw.trim().is_empty() {
                json!({})
            } else {
                serde_json::from_str(&pending.arguments_raw)
                    .unwrap_or_else(|_| json!({ "_raw": pending.arguments_raw }))
            };
            let _ = tx
                .send(Ok(StreamChunk::ToolCall {
                    id,
                    name: pending.name,
                    arguments,
                }))
                .await;
        }

        let reason = match finish_reason.as_deref() {
            Some("tool_calls" | "function_call") => "tool-calls".to_owned(),
            Some("length") => "length".to_owned(),
            Some(other) if !other.is_empty() => other.to_owned(),
            _ if had_tools => "tool-calls".to_owned(),
            _ => "stop".to_owned(),
        };
        let _ = tx.send(Ok(StreamChunk::Finish { reason })).await;
        Ok(())
    }
}

async fn handle_chat_frame(
    provider_id: &str,
    raw_data: &str,
    tool_calls: &mut BTreeMap<usize, PendingToolCall>,
    finish_reason: &mut Option<String>,
    tx: &mpsc::Sender<ProviderResult<StreamChunk>>,
) -> ProviderResult<bool> {
    let trimmed = raw_data.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }
    if trimmed == "[DONE]" {
        return Ok(true);
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return Ok(false);
    };

    if let Some(err_val) = val.get("error").filter(|e| !e.is_null()) {
        let status = err_val
            .get("status")
            .or_else(|| err_val.get("code"))
            .and_then(Value::as_u64)
            .and_then(|n| u16::try_from(n).ok())
            .filter(|&code| (400..=599).contains(&code))
            .unwrap_or(502);
        let msg = err_val
            .get("message")
            .and_then(Value::as_str)
            .map_or_else(|| err_val.to_string(), ToOwned::to_owned);
        return Err(ProviderError::HttpStatus {
            provider_id: provider_id.to_owned(),
            status,
            body: msg,
            retry_after_ms: None,
            should_retry: None,
        });
    }

    let usage_obj = val.get("usage").and_then(Value::as_object).or_else(|| {
        val.get("choices")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|c| c.get("usage"))
            .and_then(Value::as_object)
    });
    if let Some(usage) = usage_obj {
        let input = usage
            .get("prompt_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let output = usage
            .get("completion_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let reasoning = usage
            .get("completion_tokens_details")
            .and_then(|d| d.get("reasoning_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cache_read = usage
            .get("prompt_tokens_details")
            .and_then(|d| d.get("cached_tokens"))
            .and_then(Value::as_u64)
            .or_else(|| usage.get("cached_tokens").and_then(Value::as_u64))
            .or_else(|| usage.get("prompt_cache_hit_tokens").and_then(Value::as_u64))
            .or_else(|| usage.get("cache_read_input_tokens").and_then(Value::as_u64))
            .unwrap_or(0);
        let cache_write = usage
            .get("prompt_tokens_details")
            .and_then(|d| d.get("cache_write_tokens"))
            .and_then(Value::as_u64)
            .or_else(|| {
                usage
                    .get("cache_creation_input_tokens")
                    .and_then(Value::as_u64)
            })
            .unwrap_or(0);
        let _ = tx
            .send(Ok(StreamChunk::Usage(TokenUsage {
                input,
                output,
                reasoning,
                cache: TokenCacheUsage {
                    read: cache_read,
                    write: cache_write,
                },
            })))
            .await;
    }

    let Some(choice) = val
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
    else {
        return Ok(false);
    };

    if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
        *finish_reason = Some(reason.to_owned());
    }

    if let Some(delta) = choice.get("delta") {
        // Reasoning content (DeepSeek / OpenRouter / QwQ)
        if let Some(reasoning) = delta
            .get("reasoning_content")
            .or_else(|| delta.get("reasoning"))
            .and_then(Value::as_str)
            && !reasoning.is_empty()
        {
            let _ = tx
                .send(Ok(StreamChunk::ReasoningDelta(reasoning.to_owned())))
                .await;
        }
        // Visible text delta
        if let Some(content) = delta.get("content").and_then(Value::as_str)
            && !content.is_empty()
        {
            let _ = tx
                .send(Ok(StreamChunk::TextDelta(content.to_owned())))
                .await;
        }
        // Streaming tool call deltas
        if let Some(tc_list) = delta.get("tool_calls").and_then(Value::as_array) {
            for tc in tc_list {
                let incoming_id = tc
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let idx = if let Some(explicit) = tc.get("index").and_then(Value::as_u64) {
                    usize::try_from(explicit).unwrap_or(0)
                } else if let Some(id) = incoming_id {
                    if let Some((&existing_idx, _)) =
                        tool_calls.iter().find(|(_, entry)| entry.id == id)
                    {
                        existing_idx
                    } else {
                        tool_calls
                            .keys()
                            .next_back()
                            .map_or(0, |last| last.saturating_add(1))
                    }
                } else {
                    tool_calls.keys().next_back().copied().unwrap_or(0)
                };
                let entry = tool_calls.entry(idx).or_default();
                if let Some(id) = incoming_id {
                    id.clone_into(&mut entry.id);
                }
                if let Some(func) = tc.get("function") {
                    if let Some(name) = func.get("name").and_then(Value::as_str)
                        && !name.is_empty()
                        && entry.name.is_empty()
                    {
                        entry.name.push_str(name);
                    }
                    if let Some(args) = func.get("arguments").and_then(Value::as_str) {
                        entry.arguments_raw.push_str(args);
                    }
                }
            }
        }
    }

    Ok(false)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::path::PathBuf;

    use axum::Router;
    use axum::response::IntoResponse;
    use axum::routing::post;
    use pigu_schema::provider::ModelRef;
    use tokio::net::TcpListener;

    use super::*;

    #[tokio::test]
    async fn streams_reasoning_text_tool_calls_and_usage() {
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|| async {
                let sse = concat!(
                    "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think \"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"Hello \"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"Rust\"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"a.txt\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":20,\"prompt_tokens_details\":{\"cached_tokens\":3}}}\n\n",
                    "data: [DONE]\n\n"
                );
                ([("content-type", "text/event-stream")], sse).into_response()
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let provider = OpenAiChatProvider::new(
            "deepseek",
            format!("http://{addr}/v1"),
            "sk-test",
            BTreeMap::new(),
            reqwest::Client::new(),
        );
        let (tx, mut rx) = mpsc::channel(32);
        let req = ChatRequest {
            model: ModelRef {
                id: "deepseek-reasoner".into(),
                provider_id: "deepseek".into(),
                variant: None,
            },
            system: vec!["You are Pigu".into()],
            messages: vec![ChatMessage::User(vec![UserContentPart::Text("hi".into())])],
            tools: Vec::new(),
            max_tokens: Some(128),
            temperature: None,
            response_format: None,
            cwd: PathBuf::from("/tmp"),
            session_id: "ses_1".into(),
            native_session_id: None,
            mcp_bridge: None,
            native_context: None,
        };
        provider
            .stream(req, tx, CancellationToken::new())
            .await
            .unwrap();

        let mut chunks = Vec::new();
        while let Some(item) = rx.recv().await {
            chunks.push(item.unwrap());
        }
        assert!(chunks.contains(&StreamChunk::ReasoningDelta("think ".into())));
        assert!(chunks.contains(&StreamChunk::TextDelta("Hello ".into())));
        assert!(chunks.contains(&StreamChunk::TextDelta("Rust".into())));
        assert!(chunks.contains(&StreamChunk::ToolCall {
            id: "call_1".into(),
            name: "read".into(),
            arguments: json!({ "path": "a.txt" }),
        }));
        assert!(chunks.contains(&StreamChunk::Finish {
            reason: "tool-calls".into(),
        }));
    }
}
