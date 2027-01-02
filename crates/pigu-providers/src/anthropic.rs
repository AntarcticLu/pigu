//! Anthropic Messages streaming protocol (`/v1/messages`).
//!
//! Supports Claude models over official Anthropic API, `PiguToken`, and custom Anthropic gateways,
//! including extended thinking (`thinking_delta`), `tool_use` blocks, images, and prompt-cache usage.

use std::collections::BTreeMap;

use async_trait::async_trait;
use pigu_schema::provider::ProviderProtocol;
use pigu_schema::session::{ResponseFormat, TokenCacheUsage, TokenUsage};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::error::{ProviderError, ProviderResult};
use crate::multimodal::{protocol_base_url, sanitize_tool_schema};
use crate::sse::{
    SseParser, next_stream_chunk, parse_retry_after_ms, parse_should_retry, stream_idle_timeout,
};
use crate::types::{
    AssistantMessageBlock, ChatMessage, ChatRequest, LlmProvider, StreamChunk, UserContentPart,
};

const ANTHROPIC_VERSION: &str = "2023-06-01";
const DEFAULT_MAX_TOKENS: u32 = 16_384;

/// Anthropic Messages HTTP SSE client.
#[derive(Debug, Clone)]
pub struct AnthropicProvider {
    provider_id: String,
    base_url: String,
    api_key: String,
    extra_headers: BTreeMap<String, String>,
    client: reqwest::Client,
}

impl AnthropicProvider {
    /// Creates a new Anthropic Messages provider client.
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
            base_url: protocol_base_url(&base_url.into(), ProviderProtocol::Anthropic),
            api_key: api_key.into(),
            extra_headers,
            client,
        }
    }
}

struct PendingToolBlock {
    id: String,
    name: String,
    input_json: String,
}

fn build_anthropic_body(request: &ChatRequest) -> (Value, bool) {
    let mut messages = Vec::new();
    let mut pending_tool_results: Vec<Value> = Vec::new();

    let flush_tool_results = |msgs: &mut Vec<Value>, results: &mut Vec<Value>| {
        if !results.is_empty() {
            msgs.push(json!({
                "role": "user",
                "content": std::mem::take(results)
            }));
        }
    };

    for msg in &request.messages {
        match msg {
            ChatMessage::ToolResult {
                tool_call_id,
                content,
                is_error,
                ..
            } => {
                pending_tool_results.push(json!({
                    "type": "tool_result",
                    "tool_use_id": sanitize_anthropic_tool_id(tool_call_id),
                    "content": content,
                    "is_error": is_error,
                }));
            }
            ChatMessage::User(parts) => {
                let mut blocks = std::mem::take(&mut pending_tool_results);
                for part in parts {
                    match part {
                        UserContentPart::Text(t) => {
                            blocks.push(json!({ "type": "text", "text": t }));
                        }
                        UserContentPart::ImageBase64 { mime, data } => {
                            blocks.push(json!({
                                "type": "image",
                                "source": {
                                    "type": "base64",
                                    "media_type": mime,
                                    "data": data,
                                }
                            }));
                        }
                        UserContentPart::FileBase64 { mime, data, .. } => {
                            if mime == "application/pdf" {
                                blocks.push(json!({
                                    "type": "document",
                                    "source": {
                                        "type": "base64",
                                        "media_type": mime,
                                        "data": data,
                                    }
                                }));
                            } else {
                                blocks.push(json!({
                                    "type": "text",
                                    "text": format!("[Attached binary file: {mime}]")
                                }));
                            }
                        }
                    }
                }
                messages.push(json!({ "role": "user", "content": blocks }));
            }
            ChatMessage::Assistant(blocks) => {
                flush_tool_results(&mut messages, &mut pending_tool_results);
                let content = blocks
                    .iter()
                    .filter_map(|block| match block {
                        AssistantMessageBlock::Text(t) if !t.is_empty() => {
                            Some(json!({ "type": "text", "text": t }))
                        }
                        AssistantMessageBlock::ReasoningNative { text, native } => {
                            if let Some(redacted) = native
                                .get("redactedData")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                return Some(json!({
                                    "type": "redacted_thinking",
                                    "data": redacted,
                                }));
                            }
                            if let Some(sig) = native
                                .get("signature")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                return Some(json!({
                                    "type": "thinking",
                                    "thinking": text,
                                    "signature": sig,
                                }));
                            }
                            None
                        }
                        AssistantMessageBlock::Text(_) | AssistantMessageBlock::Reasoning(_) => {
                            None
                        }
                        AssistantMessageBlock::ToolCall {
                            id,
                            name,
                            arguments,
                        } => Some(json!({
                            "type": "tool_use",
                            "id": sanitize_anthropic_tool_id(id),
                            "name": name,
                            "input": arguments,
                        })),
                    })
                    .collect::<Vec<_>>();
                if !content.is_empty() {
                    messages.push(json!({ "role": "assistant", "content": content }));
                }
            }
        }
    }
    flush_tool_results(&mut messages, &mut pending_tool_results);

    let mut max_tokens = request.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS);
    let mut thinking_enabled = false;

    let mut body = serde_json::Map::new();
    body.insert("model".to_owned(), Value::String(request.model.id.clone()));
    body.insert("messages".to_owned(), Value::Array(messages));
    body.insert("stream".to_owned(), Value::Bool(true));

    if let Some(variant) = request
        .model
        .variant
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("default"))
    {
        thinking_enabled = apply_anthropic_thinking_variant(
            &mut body,
            &request.model.id,
            variant,
            &mut max_tokens,
        );
    }
    body.insert("max_tokens".to_owned(), Value::from(max_tokens));

    let mut system = request
        .system
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    if let Some(ref fmt) = request.response_format {
        let constraint = match fmt {
            ResponseFormat::Text => None,
            ResponseFormat::JsonObject => Some(
                "Output constraint: respond with ONLY a single valid JSON object. Do not wrap it in markdown code fences or include any prose outside the JSON object.".to_owned(),
            ),
            ResponseFormat::JsonSchema {
                name,
                description,
                schema,
                ..
            } => {
                let schema_str = serde_json::to_string(schema).unwrap_or_else(|_| "{}".to_owned());
                let desc_part = description
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(|d| format!(" ({d})"))
                    .unwrap_or_default();
                Some(format!(
                    "Output constraint: respond with ONLY a single valid JSON value matching schema `{name}`{desc_part}: {schema_str}. Do not wrap in markdown code fences or include any prose outside the JSON."
                ))
            }
        };
        if let Some(note) = constraint {
            if !system.is_empty() {
                system.push_str("\n\n");
            }
            system.push_str(&note);
        }
    }
    if !system.is_empty() {
        body.insert(
            "system".to_owned(),
            json!([{
                "type": "text",
                "text": system,
                "cache_control": { "type": "ephemeral" }
            }]),
        );
    }
    // Anthropic rejects explicit `temperature` when extended/adaptive thinking is enabled.
    if !thinking_enabled && let Some(temp) = request.temperature {
        body.insert("temperature".to_owned(), Value::from(temp));
    }
    if !request.tools.is_empty() {
        let last_idx = request.tools.len().saturating_sub(1);
        let tools = request
            .tools
            .iter()
            .enumerate()
            .map(|(idx, t)| {
                let mut tool_obj = json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": sanitize_tool_schema(&t.parameters, ProviderProtocol::Anthropic),
                });
                if idx == last_idx
                    && let Some(map) = tool_obj.as_object_mut()
                {
                    map.insert(
                        "cache_control".to_owned(),
                        json!({ "type": "ephemeral" }),
                    );
                }
                tool_obj
            })
            .collect::<Vec<_>>();
        body.insert("tools".to_owned(), Value::Array(tools));
    }
    (Value::Object(body), thinking_enabled)
}

fn sanitize_anthropic_tool_id(raw: &str) -> String {
    let scrubbed: String = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if scrubbed.is_empty() {
        "tool_0".to_owned()
    } else {
        scrubbed
    }
}

fn is_manual_thinking_claude(model_id: &str) -> bool {
    let lower = model_id.to_ascii_lowercase();
    lower.contains("3-7")
        || lower.contains("3.7")
        || lower.contains("-4-0")
        || lower.contains("-4.0")
        || lower.contains("-4-1")
        || lower.contains("-4.1")
        || lower.contains("-4-2")
        || lower.contains("-4.2")
        || lower.contains("-4-5")
        || lower.contains("-4.5")
        || lower.contains("-4-2025")
        || lower.ends_with("-4")
}

fn apply_anthropic_thinking_variant(
    body: &mut serde_json::Map<String, Value>,
    model_id: &str,
    variant: &str,
    max_tokens: &mut u32,
) -> bool {
    let lower = variant.to_ascii_lowercase();
    if lower == "none" {
        body.insert("thinking".to_owned(), json!({ "type": "disabled" }));
        return false;
    }
    if !matches!(lower.as_str(), "low" | "medium" | "high" | "xhigh" | "max") {
        return false;
    }
    if is_manual_thinking_claude(model_id) {
        let budget: u32 = match lower.as_str() {
            "low" => 2_048,
            "medium" => 6_144,
            "high" => 10_240,
            _ => 16_000,
        };
        if *max_tokens <= budget {
            *max_tokens = budget.saturating_add(8_192);
        }
        body.insert(
            "thinking".to_owned(),
            json!({ "type": "enabled", "budget_tokens": budget }),
        );
        return true;
    }
    body.insert(
        "thinking".to_owned(),
        json!({ "type": "adaptive", "display": "summarized" }),
    );
    body.insert("output_config".to_owned(), json!({ "effort": lower }));
    true
}

#[async_trait]
impl LlmProvider for AnthropicProvider {
    async fn stream(
        &self,
        request: ChatRequest,
        tx: mpsc::Sender<ProviderResult<StreamChunk>>,
        cancel: CancellationToken,
    ) -> ProviderResult<()> {
        let url = format!("{}/messages", self.base_url);
        let (body, thinking_enabled) = build_anthropic_body(&request);

        let mut builder = self
            .client
            .post(&url)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .json(&body);
        if thinking_enabled {
            builder = builder.header("anthropic-beta", "interleaved-thinking-2025-05-14");
        }
        if !self.api_key.trim().is_empty() {
            builder = builder.header("x-api-key", self.api_key.trim());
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
        let mut frame_state = AnthropicFrameState::default();
        let mut byte_stream = resp.bytes_stream();
        let idle_timeout = stream_idle_timeout();

        while let Some(bytes) =
            next_stream_chunk(&mut byte_stream, &cancel, &self.provider_id, idle_timeout).await?
        {
            for frame in parser.push(&bytes) {
                handle_anthropic_frame(
                    &self.provider_id,
                    frame.event.as_deref(),
                    &frame.data,
                    &mut frame_state,
                    &tx,
                )
                .await?;
            }
        }
        for frame in parser.finish() {
            handle_anthropic_frame(
                &self.provider_id,
                frame.event.as_deref(),
                &frame.data,
                &mut frame_state,
                &tx,
            )
            .await?;
        }

        if frame_state.usage.total() > 0 {
            let _ = tx.send(Ok(StreamChunk::Usage(frame_state.usage))).await;
        }
        let reason = match frame_state.stop_reason.as_deref() {
            Some("tool_use") => "tool-calls".to_owned(),
            Some("max_tokens") => "length".to_owned(),
            _ if frame_state.emitted_tool => "tool-calls".to_owned(),
            _ => "stop".to_owned(),
        };
        let _ = tx.send(Ok(StreamChunk::Finish { reason })).await;
        Ok(())
    }
}

#[derive(Default)]
struct AnthropicFrameState {
    active_tools: BTreeMap<usize, PendingToolBlock>,
    usage: TokenUsage,
    stop_reason: Option<String>,
    emitted_tool: bool,
}

async fn handle_anthropic_frame(
    provider_id: &str,
    event_name: Option<&str>,
    raw_data: &str,
    state: &mut AnthropicFrameState,
    tx: &mpsc::Sender<ProviderResult<StreamChunk>>,
) -> ProviderResult<()> {
    let trimmed = raw_data.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return Ok(());
    };
    let kind = val
        .get("type")
        .and_then(Value::as_str)
        .or(event_name)
        .unwrap_or_default();

    match kind {
        "error" => {
            let err_obj = val.get("error").unwrap_or(&val);
            let msg = err_obj
                .get("message")
                .and_then(Value::as_str)
                .map_or_else(|| err_obj.to_string(), ToOwned::to_owned);
            let err_type = err_obj
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let (status, should_retry) = match err_type {
                "overloaded_error" => (529, None),
                "rate_limit_error" => (429, None),
                "invalid_request_error" | "request_too_large" => (400, Some(false)),
                "authentication_error" => (401, Some(false)),
                "permission_error" | "billing_error" => (403, Some(false)),
                "not_found_error" => (404, Some(false)),
                _ => (502, None),
            };
            return Err(ProviderError::HttpStatus {
                provider_id: provider_id.to_owned(),
                status,
                body: msg,
                retry_after_ms: None,
                should_retry,
            });
        }
        "message_start" => {
            if let Some(u) = val
                .get("message")
                .and_then(|m| m.get("usage"))
                .and_then(Value::as_object)
            {
                state.usage.input = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                state.usage.cache = TokenCacheUsage {
                    read: u
                        .get("cache_read_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    write: u
                        .get("cache_creation_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                };
            }
        }
        "content_block_start" => {
            let index =
                usize::try_from(val.get("index").and_then(Value::as_u64).unwrap_or(0)).unwrap_or(0);
            if let Some(block) = val.get("content_block") {
                match block.get("type").and_then(Value::as_str) {
                    Some("tool_use") => {
                        let id = block
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        state.active_tools.insert(
                            index,
                            PendingToolBlock {
                                id,
                                name,
                                input_json: String::new(),
                            },
                        );
                    }
                    Some("redacted_thinking") => {
                        if let Some(data) = block
                            .get("data")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            let _ = tx
                                .send(Ok(StreamChunk::ReasoningMetadata(json!({
                                    "redactedData": data
                                }))))
                                .await;
                        }
                    }
                    _ => {}
                }
            }
        }
        "content_block_delta" => {
            let index =
                usize::try_from(val.get("index").and_then(Value::as_u64).unwrap_or(0)).unwrap_or(0);
            if let Some(delta) = val.get("delta") {
                match delta.get("type").and_then(Value::as_str) {
                    Some("text_delta") => {
                        if let Some(text) = delta.get("text").and_then(Value::as_str)
                            && !text.is_empty()
                        {
                            let _ = tx.send(Ok(StreamChunk::TextDelta(text.to_owned()))).await;
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(thinking) = delta.get("thinking").and_then(Value::as_str)
                            && !thinking.is_empty()
                        {
                            let _ = tx
                                .send(Ok(StreamChunk::ReasoningDelta(thinking.to_owned())))
                                .await;
                        }
                    }
                    Some("signature_delta") => {
                        if let Some(sig) = delta.get("signature").and_then(Value::as_str)
                            && !sig.is_empty()
                        {
                            let _ = tx
                                .send(Ok(StreamChunk::ReasoningMetadata(json!({
                                    "signatureDelta": sig
                                }))))
                                .await;
                        }
                    }
                    Some("input_json_delta") => {
                        if let Some(partial) = delta.get("partial_json").and_then(Value::as_str)
                            && let Some(tool) = state.active_tools.get_mut(&index)
                        {
                            tool.input_json.push_str(partial);
                        }
                    }
                    _ => {}
                }
            }
        }
        "content_block_stop" => {
            let index =
                usize::try_from(val.get("index").and_then(Value::as_u64).unwrap_or(0)).unwrap_or(0);
            if let Some(tool) = state.active_tools.remove(&index) {
                state.emitted_tool = true;
                let arguments = if tool.input_json.trim().is_empty() {
                    json!({})
                } else {
                    serde_json::from_str(&tool.input_json)
                        .unwrap_or_else(|_| json!({ "_raw": tool.input_json }))
                };
                let _ = tx
                    .send(Ok(StreamChunk::ToolCall {
                        id: tool.id,
                        name: tool.name,
                        arguments,
                    }))
                    .await;
            }
        }
        "message_delta" => {
            if let Some(reason) = val
                .get("delta")
                .and_then(|d| d.get("stop_reason"))
                .and_then(Value::as_str)
            {
                state.stop_reason = Some(reason.to_owned());
            }
            if let Some(output) = val
                .get("usage")
                .and_then(|u| u.get("output_tokens"))
                .and_then(Value::as_u64)
            {
                state.usage.output = output;
            }
            if let Some(thinking_tokens) = val
                .get("usage")
                .and_then(|u| u.get("output_tokens_details"))
                .and_then(|d| d.get("thinking_tokens"))
                .and_then(Value::as_u64)
            {
                state.usage.reasoning = thinking_tokens;
            }
        }
        _ => {}
    }
    Ok(())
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
    async fn streams_anthropic_thinking_text_tool_use_and_cache_usage() {
        let app = Router::new().route(
            "/v1/messages",
            post(|| async {
                let sse = concat!(
                    "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":50,\"cache_read_input_tokens\":12,\"cache_creation_input_tokens\":4}}}\n\n",
                    "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\"}}\n\n",
                    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"hmm\"}}\n\n",
                    "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\"}}\n\n",
                    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi claude\"}}\n\n",
                    "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"shell\"}}\n\n",
                    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"command\\\":\\\"ls\\\"}\"}}\n\n",
                    "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":2}\n\n",
                    "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":18}}\n\n"
                );
                ([("content-type", "text/event-stream")], sse).into_response()
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let provider = AnthropicProvider::new(
            "anthropic",
            format!("http://{addr}/v1"),
            "sk-ant",
            BTreeMap::new(),
            reqwest::Client::new(),
        );
        let (tx, mut rx) = mpsc::channel(32);
        let req = ChatRequest {
            model: ModelRef {
                id: "claude-sonnet-4-6".into(),
                provider_id: "anthropic".into(),
                variant: None,
            },
            system: vec!["System".into()],
            messages: vec![ChatMessage::User(vec![UserContentPart::Text("run".into())])],
            tools: Vec::new(),
            max_tokens: Some(256),
            temperature: None,
            response_format: None,
            cwd: PathBuf::from("/tmp"),
            session_id: "ses_a".into(),
            native_session_id: None,
            mcp_bridge: None,
            native_context: None,
        };
        provider
            .stream(req, tx, CancellationToken::new())
            .await
            .unwrap();

        let mut chunks = Vec::new();
        while let Some(c) = rx.recv().await {
            chunks.push(c.unwrap());
        }
        assert!(chunks.contains(&StreamChunk::ReasoningDelta("hmm".into())));
        assert!(chunks.contains(&StreamChunk::TextDelta("hi claude".into())));
        assert!(chunks.contains(&StreamChunk::ToolCall {
            id: "toolu_1".into(),
            name: "shell".into(),
            arguments: json!({ "command": "ls" }),
        }));
        assert!(chunks.contains(&StreamChunk::Usage(TokenUsage {
            input: 50,
            output: 18,
            reasoning: 0,
            cache: TokenCacheUsage { read: 12, write: 4 },
        })));
    }
}
