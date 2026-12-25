//! Anthropic Messages streaming protocol (`/v1/messages`).
//!
//! Supports Claude models over official Anthropic API, `PiguToken`, and custom Anthropic gateways,
//! including extended thinking (`thinking_delta`), `tool_use` blocks, images, and prompt-cache usage.

use std::collections::BTreeMap;

use async_trait::async_trait;
use pigu_schema::provider::ProviderProtocol;
use pigu_schema::session::{TokenCacheUsage, TokenUsage};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::error::{ProviderError, ProviderResult};
use crate::multimodal::protocol_base_url;
use crate::sse::{
    SseParser, next_stream_chunk, parse_retry_after_ms, parse_should_retry, stream_idle_timeout,
};
use crate::types::{
    AssistantMessageBlock, ChatMessage, ChatRequest, LlmProvider, StreamChunk, UserContentPart,
};

const ANTHROPIC_VERSION: &str = "2023-06-01";
const DEFAULT_MAX_TOKENS: u32 = 8_192;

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

fn build_anthropic_body(request: &ChatRequest) -> Value {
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
                    "tool_use_id": tool_call_id,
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
                        AssistantMessageBlock::Text(_) | AssistantMessageBlock::Reasoning(_) => {
                            None
                        }
                        AssistantMessageBlock::ToolCall {
                            id,
                            name,
                            arguments,
                        } => Some(json!({
                            "type": "tool_use",
                            "id": id,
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

    let mut body = serde_json::Map::new();
    body.insert("model".to_owned(), Value::String(request.model.id.clone()));
    body.insert(
        "max_tokens".to_owned(),
        Value::from(request.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS)),
    );
    body.insert("messages".to_owned(), Value::Array(messages));
    body.insert("stream".to_owned(), Value::Bool(true));

    let system = request
        .system
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    if !system.is_empty() {
        body.insert("system".to_owned(), Value::String(system));
    }
    if let Some(temp) = request.temperature {
        body.insert("temperature".to_owned(), Value::from(temp));
    }
    if !request.tools.is_empty() {
        let tools = request
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.parameters,
                })
            })
            .collect::<Vec<_>>();
        body.insert("tools".to_owned(), Value::Array(tools));
    }
    Value::Object(body)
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
        let body = build_anthropic_body(&request);

        let mut builder = self
            .client
            .post(&url)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .json(&body);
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
        let mut active_tools: BTreeMap<usize, PendingToolBlock> = BTreeMap::new();
        let mut usage = TokenUsage::default();
        let mut stop_reason: Option<String> = None;
        let mut emitted_tool = false;
        let mut byte_stream = resp.bytes_stream();
        let idle_timeout = stream_idle_timeout();

        while let Some(bytes) =
            next_stream_chunk(&mut byte_stream, &cancel, &self.provider_id, idle_timeout).await?
        {
            for frame in parser.push(&bytes) {
                handle_anthropic_frame(
                    frame.event.as_deref(),
                    &frame.data,
                    &mut active_tools,
                    &mut usage,
                    &mut stop_reason,
                    &mut emitted_tool,
                    &tx,
                )
                .await;
            }
        }
        for frame in parser.finish() {
            handle_anthropic_frame(
                frame.event.as_deref(),
                &frame.data,
                &mut active_tools,
                &mut usage,
                &mut stop_reason,
                &mut emitted_tool,
                &tx,
            )
            .await;
        }

        if usage.total() > 0 {
            let _ = tx.send(Ok(StreamChunk::Usage(usage))).await;
        }
        let reason = match stop_reason.as_deref() {
            Some("tool_use") => "tool-calls".to_owned(),
            Some("max_tokens") => "length".to_owned(),
            _ if emitted_tool => "tool-calls".to_owned(),
            _ => "stop".to_owned(),
        };
        let _ = tx.send(Ok(StreamChunk::Finish { reason })).await;
        Ok(())
    }
}

async fn handle_anthropic_frame(
    event_name: Option<&str>,
    raw_data: &str,
    active_tools: &mut BTreeMap<usize, PendingToolBlock>,
    usage: &mut TokenUsage,
    stop_reason: &mut Option<String>,
    emitted_tool: &mut bool,
    tx: &mpsc::Sender<ProviderResult<StreamChunk>>,
) {
    let trimmed = raw_data.trim();
    if trimmed.is_empty() {
        return;
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return;
    };
    let kind = val
        .get("type")
        .and_then(Value::as_str)
        .or(event_name)
        .unwrap_or_default();

    match kind {
        "message_start" => {
            if let Some(u) = val
                .get("message")
                .and_then(|m| m.get("usage"))
                .and_then(Value::as_object)
            {
                usage.input = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                usage.cache = TokenCacheUsage {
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
            if let Some(block) = val.get("content_block")
                && block.get("type").and_then(Value::as_str) == Some("tool_use")
            {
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
                active_tools.insert(
                    index,
                    PendingToolBlock {
                        id,
                        name,
                        input_json: String::new(),
                    },
                );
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
                    Some("input_json_delta") => {
                        if let Some(partial) = delta.get("partial_json").and_then(Value::as_str)
                            && let Some(tool) = active_tools.get_mut(&index)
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
            if let Some(tool) = active_tools.remove(&index) {
                *emitted_tool = true;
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
                *stop_reason = Some(reason.to_owned());
            }
            if let Some(output) = val
                .get("usage")
                .and_then(|u| u.get("output_tokens"))
                .and_then(Value::as_u64)
            {
                usage.output = output;
            }
        }
        _ => {}
    }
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
