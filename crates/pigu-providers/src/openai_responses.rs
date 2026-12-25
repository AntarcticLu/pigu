//! `OpenAI` Responses streaming protocol (`/v1/responses`).
//!
//! Used for `GPT-5+`, `o1`/`o3`/`o4`, `Codex`, and `PiguToken` Responses-protocol endpoints.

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

/// `OpenAI` Responses API HTTP SSE client.
#[derive(Debug, Clone)]
pub struct OpenAiResponsesProvider {
    provider_id: String,
    base_url: String,
    api_key: String,
    extra_headers: BTreeMap<String, String>,
    client: reqwest::Client,
}

impl OpenAiResponsesProvider {
    /// Creates a new `OpenAI` Responses API client.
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
            base_url: protocol_base_url(&base_url.into(), ProviderProtocol::OpenAiResponses),
            api_key: api_key.into(),
            extra_headers,
            client,
        }
    }
}

#[derive(Default)]
struct PendingFunctionCall {
    call_id: String,
    name: String,
    arguments_raw: String,
    emitted: bool,
}

fn build_responses_body(request: &ChatRequest) -> Value {
    let mut input = Vec::new();
    for msg in &request.messages {
        match msg {
            ChatMessage::User(parts) => {
                let content = parts
                    .iter()
                    .map(|p| match p {
                        UserContentPart::Text(t) => json!({ "type": "input_text", "text": t }),
                        UserContentPart::ImageBase64 { mime, data } => json!({
                            "type": "input_image",
                            "image_url": format!("data:{mime};base64,{data}")
                        }),
                    })
                    .collect::<Vec<_>>();
                input.push(json!({ "role": "user", "content": content }));
            }
            ChatMessage::Assistant(blocks) => {
                let mut text_parts = Vec::new();
                for block in blocks {
                    match block {
                        AssistantMessageBlock::Text(t) => {
                            text_parts.push(json!({ "type": "output_text", "text": t }));
                        }
                        AssistantMessageBlock::Reasoning(_) => {}
                        AssistantMessageBlock::ToolCall {
                            id,
                            name,
                            arguments,
                        } => {
                            if !text_parts.is_empty() {
                                input.push(json!({
                                    "role": "assistant",
                                    "content": std::mem::take(&mut text_parts)
                                }));
                            }
                            input.push(json!({
                                "type": "function_call",
                                "call_id": id,
                                "name": name,
                                "arguments": serde_json::to_string(arguments).unwrap_or_else(|_| "{}".to_owned()),
                            }));
                        }
                    }
                }
                if !text_parts.is_empty() {
                    input.push(json!({ "role": "assistant", "content": text_parts }));
                }
            }
            ChatMessage::ToolResult {
                tool_call_id,
                content,
                ..
            } => {
                input.push(json!({
                    "type": "function_call_output",
                    "call_id": tool_call_id,
                    "output": content,
                }));
            }
        }
    }

    let mut body = serde_json::Map::new();
    body.insert("model".to_owned(), Value::String(request.model.id.clone()));
    body.insert("input".to_owned(), Value::Array(input));
    body.insert("stream".to_owned(), Value::Bool(true));

    let instructions = request
        .system
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    if !instructions.is_empty() {
        body.insert("instructions".to_owned(), Value::String(instructions));
    }
    if let Some(max_tokens) = request.max_tokens {
        body.insert("max_output_tokens".to_owned(), Value::from(max_tokens));
    }
    if let Some(variant) = request.model.variant.as_deref()
        && matches!(variant, "low" | "medium" | "high" | "xhigh")
    {
        body.insert("reasoning".to_owned(), json!({ "effort": variant }));
    }
    if !request.tools.is_empty() {
        let tools = request
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                })
            })
            .collect::<Vec<_>>();
        body.insert("tools".to_owned(), Value::Array(tools));
    }
    Value::Object(body)
}

#[async_trait]
impl LlmProvider for OpenAiResponsesProvider {
    async fn stream(
        &self,
        request: ChatRequest,
        tx: mpsc::Sender<ProviderResult<StreamChunk>>,
        cancel: CancellationToken,
    ) -> ProviderResult<()> {
        let url = format!("{}/responses", self.base_url);
        let body = build_responses_body(&request);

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
        let mut calls: BTreeMap<String, PendingFunctionCall> = BTreeMap::new();
        let mut emitted_any_tool = false;
        let mut byte_stream = resp.bytes_stream();
        let idle_timeout = stream_idle_timeout();

        while let Some(bytes) =
            next_stream_chunk(&mut byte_stream, &cancel, &self.provider_id, idle_timeout).await?
        {
            for frame in parser.push(&bytes) {
                handle_responses_frame(
                    frame.event.as_deref(),
                    &frame.data,
                    &mut calls,
                    &mut emitted_any_tool,
                    &tx,
                )
                .await;
            }
        }
        for frame in parser.finish() {
            handle_responses_frame(
                frame.event.as_deref(),
                &frame.data,
                &mut calls,
                &mut emitted_any_tool,
                &tx,
            )
            .await;
        }

        // Flush any unemitted function calls.
        for (item_id, pending) in calls {
            if pending.emitted || pending.name.is_empty() {
                continue;
            }
            emitted_any_tool = true;
            let id = if pending.call_id.is_empty() {
                item_id
            } else {
                pending.call_id
            };
            let arguments =
                serde_json::from_str(&pending.arguments_raw).unwrap_or_else(|_| json!({}));
            let _ = tx
                .send(Ok(StreamChunk::ToolCall {
                    id,
                    name: pending.name,
                    arguments,
                }))
                .await;
        }

        let reason = if emitted_any_tool {
            "tool-calls".to_owned()
        } else {
            "stop".to_owned()
        };
        let _ = tx.send(Ok(StreamChunk::Finish { reason })).await;
        Ok(())
    }
}

async fn handle_responses_frame(
    event_name: Option<&str>,
    raw_data: &str,
    calls: &mut BTreeMap<String, PendingFunctionCall>,
    emitted_any_tool: &mut bool,
    tx: &mpsc::Sender<ProviderResult<StreamChunk>>,
) {
    let trimmed = raw_data.trim();
    if trimmed.is_empty() || trimmed == "[DONE]" {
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
        "response.output_text.delta" => {
            if let Some(delta) = val.get("delta").and_then(Value::as_str)
                && !delta.is_empty()
            {
                let _ = tx.send(Ok(StreamChunk::TextDelta(delta.to_owned()))).await;
            }
        }
        "response.reasoning_summary_text.delta" | "response.reasoning.delta" => {
            if let Some(delta) = val.get("delta").and_then(Value::as_str)
                && !delta.is_empty()
            {
                let _ = tx
                    .send(Ok(StreamChunk::ReasoningDelta(delta.to_owned())))
                    .await;
            }
        }
        "response.output_item.added" => {
            if let Some(item) = val.get("item")
                && item.get("type").and_then(Value::as_str) == Some("function_call")
            {
                let key = item
                    .get("id")
                    .or_else(|| item.get("call_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("call_0")
                    .to_owned();
                let entry = calls.entry(key).or_default();
                if let Some(cid) = item.get("call_id").and_then(Value::as_str) {
                    cid.clone_into(&mut entry.call_id);
                }
                if let Some(name) = item.get("name").and_then(Value::as_str) {
                    name.clone_into(&mut entry.name);
                }
            }
        }
        "response.function_call_arguments.delta" => {
            let key = val
                .get("item_id")
                .and_then(Value::as_str)
                .unwrap_or("call_0")
                .to_owned();
            if let Some(delta) = val.get("delta").and_then(Value::as_str) {
                calls.entry(key).or_default().arguments_raw.push_str(delta);
            }
        }
        "response.function_call_arguments.done" => {
            let key = val
                .get("item_id")
                .and_then(Value::as_str)
                .unwrap_or("call_0")
                .to_owned();
            let entry = calls.entry(key.clone()).or_default();
            if let Some(args) = val.get("arguments").and_then(Value::as_str) {
                args.clone_into(&mut entry.arguments_raw);
            }
            if let Some(name) = val.get("name").and_then(Value::as_str) {
                name.clone_into(&mut entry.name);
            }
            if !entry.emitted && !entry.name.is_empty() {
                entry.emitted = true;
                *emitted_any_tool = true;
                let id = if entry.call_id.is_empty() {
                    key
                } else {
                    entry.call_id.clone()
                };
                let arguments =
                    serde_json::from_str(&entry.arguments_raw).unwrap_or_else(|_| json!({}));
                let _ = tx
                    .send(Ok(StreamChunk::ToolCall {
                        id,
                        name: entry.name.clone(),
                        arguments,
                    }))
                    .await;
            }
        }
        "response.completed" => {
            if let Some(usage) = val
                .get("response")
                .and_then(|r| r.get("usage"))
                .and_then(Value::as_object)
            {
                let input = usage
                    .get("input_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let output = usage
                    .get("output_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let reasoning = usage
                    .get("output_tokens_details")
                    .and_then(|d| d.get("reasoning_tokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let cache_read = usage
                    .get("input_tokens_details")
                    .and_then(|d| d.get("cached_tokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let _ = tx
                    .send(Ok(StreamChunk::Usage(TokenUsage {
                        input,
                        output,
                        reasoning,
                        cache: TokenCacheUsage {
                            read: cache_read,
                            write: 0,
                        },
                    })))
                    .await;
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
    async fn streams_responses_api_text_and_function_call() {
        let app = Router::new().route(
            "/v1/responses",
            post(|| async {
                let sse = concat!(
                    "event: response.reasoning_summary_text.delta\ndata: {\"type\":\"response.reasoning_summary_text.delta\",\"delta\":\"plan\"}\n\n",
                    "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Done\"}\n\n",
                    "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"item\":{\"id\":\"fc_1\",\"type\":\"function_call\",\"call_id\":\"call_r1\",\"name\":\"grep\"}}\n\n",
                    "event: response.function_call_arguments.done\ndata: {\"type\":\"response.function_call_arguments.done\",\"item_id\":\"fc_1\",\"arguments\":\"{\\\"pattern\\\":\\\"fn main\\\"}\"}\n\n",
                    "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":5,\"output_tokens\":8}}}\n\n"
                );
                ([("content-type", "text/event-stream")], sse).into_response()
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let provider = OpenAiResponsesProvider::new(
            "openai",
            format!("http://{addr}/v1"),
            "sk-test",
            BTreeMap::new(),
            reqwest::Client::new(),
        );
        let (tx, mut rx) = mpsc::channel(32);
        let req = ChatRequest {
            model: ModelRef {
                id: "gpt-5.4".into(),
                provider_id: "openai".into(),
                variant: Some("high".into()),
            },
            system: vec!["System".into()],
            messages: vec![ChatMessage::User(vec![UserContentPart::Text("go".into())])],
            tools: Vec::new(),
            max_tokens: None,
            temperature: None,
            cwd: PathBuf::from("/tmp"),
            session_id: "ses_r".into(),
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
        assert!(chunks.contains(&StreamChunk::ReasoningDelta("plan".into())));
        assert!(chunks.contains(&StreamChunk::TextDelta("Done".into())));
        assert!(chunks.contains(&StreamChunk::ToolCall {
            id: "call_r1".into(),
            name: "grep".into(),
            arguments: json!({ "pattern": "fn main" }),
        }));
    }
}
