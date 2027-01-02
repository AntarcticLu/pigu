//! `OpenAI` Responses streaming protocol (`/v1/responses`).
//!
//! Used for `GPT-5+`, `o1`/`o3`/`o4`, `Codex`, and `PiguToken` Responses-protocol endpoints.

use std::collections::BTreeMap;

use async_trait::async_trait;
use pigu_schema::provider::ProviderProtocol;
use pigu_schema::session::{ResponseFormat, TokenCacheUsage, TokenUsage};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::error::{ProviderError, ProviderResult};
use crate::multimodal::{
    EndpointKind, detect_endpoint_kind, protocol_base_url, sanitize_tool_schema,
};
use crate::openai_chat::OpenAiChatProvider;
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

fn build_responses_body(request: &ChatRequest, base_url: &str) -> Value {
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
                        UserContentPart::FileBase64 { mime, data, name } => json!({
                            "type": "input_file",
                            "filename": name.as_deref().unwrap_or("attachment"),
                            "file_data": format!("data:{mime};base64,{data}")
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
                        AssistantMessageBlock::ReasoningNative { text, native } => {
                            if let Some(enc) = native
                                .get("encryptedContent")
                                .or_else(|| native.get("encrypted_content"))
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                if !text_parts.is_empty() {
                                    input.push(json!({
                                        "role": "assistant",
                                        "content": std::mem::take(&mut text_parts)
                                    }));
                                }
                                let mut item = serde_json::Map::new();
                                item.insert(
                                    "type".to_owned(),
                                    Value::String("reasoning".to_owned()),
                                );
                                if let Some(rid) = native
                                    .get("itemId")
                                    .or_else(|| native.get("id"))
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                {
                                    item.insert("id".to_owned(), Value::String(rid.to_owned()));
                                }
                                item.insert(
                                    "encrypted_content".to_owned(),
                                    Value::String(enc.to_owned()),
                                );
                                let summary = if text.is_empty() {
                                    Vec::new()
                                } else {
                                    vec![json!({ "type": "summary_text", "text": text })]
                                };
                                item.insert("summary".to_owned(), Value::Array(summary));
                                input.push(Value::Object(item));
                            }
                        }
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
    body.insert("store".to_owned(), Value::Bool(false));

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
    let is_official = detect_endpoint_kind(Some(base_url)) == EndpointKind::OpenAiOfficial;
    if is_official && let Some(max_tokens) = request.max_tokens {
        body.insert("max_output_tokens".to_owned(), Value::from(max_tokens));
    }
    if !request.session_id.is_empty() {
        body.insert(
            "prompt_cache_key".to_owned(),
            Value::String(request.session_id.clone()),
        );
    }
    let mut reasoning_configured = false;
    if let Some(variant) = request
        .model
        .variant
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("default"))
    {
        let normalized = match variant.to_ascii_lowercase().as_str() {
            "none" => Some("none"),
            "minimal" => Some("minimal"),
            "low" => Some("low"),
            "medium" => Some("medium"),
            "high" => Some("high"),
            "xhigh" | "max" => Some("xhigh"),
            _ => None,
        };
        if let Some(effort) = normalized {
            body.insert(
                "reasoning".to_owned(),
                json!({ "effort": effort, "summary": "auto" }),
            );
            body.insert("include".to_owned(), json!(["reasoning.encrypted_content"]));
            reasoning_configured = true;
        }
    }
    if !reasoning_configured && is_reasoning_responses_model(&request.model.id) {
        body.insert("include".to_owned(), json!(["reasoning.encrypted_content"]));
    }
    if let Some(ref fmt) = request.response_format {
        match fmt {
            ResponseFormat::Text => {}
            ResponseFormat::JsonObject => {
                body.insert(
                    "text".to_owned(),
                    json!({ "format": { "type": "json_object" } }),
                );
            }
            ResponseFormat::JsonSchema {
                name,
                description,
                schema,
                strict,
            } => {
                let mut fmt_obj = json!({
                    "type": "json_schema",
                    "name": name,
                    "schema": schema,
                    "strict": strict.unwrap_or(true),
                });
                if let Some(desc) = description.as_deref().filter(|s| !s.trim().is_empty())
                    && let Some(map) = fmt_obj.as_object_mut()
                {
                    map.insert("description".to_owned(), Value::String(desc.to_owned()));
                }
                body.insert("text".to_owned(), json!({ "format": fmt_obj }));
            }
        }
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
                    "parameters": sanitize_tool_schema(&t.parameters, ProviderProtocol::OpenAiResponses),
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
        let mut body = build_responses_body(&request, &self.base_url);

        let send_request = |payload: &Value| {
            let mut builder = self.client.post(&url).json(payload);
            if !self.api_key.trim().is_empty() {
                builder = builder.bearer_auth(self.api_key.trim());
            }
            if !request.session_id.is_empty() {
                builder = builder
                    .header("session-id", &request.session_id)
                    .header("thread-id", &request.session_id);
            }
            for (k, v) in &self.extra_headers {
                builder = builder.header(k, v);
            }
            builder.send()
        };

        let initial_resp = tokio::select! {
            () = cancel.cancelled() => return Err(ProviderError::Cancelled),
            res = send_request(&body) => res?,
        };
        let resp = if initial_resp.status().is_success() {
            initial_resp
        } else {
            let mut status = initial_resp.status();
            let mut retry_after_ms = parse_retry_after_ms(initial_resp.headers());
            let mut should_retry = parse_should_retry(initial_resp.headers());
            let mut err_body = initial_resp.text().await.unwrap_or_default();
            let err_lower = err_body.to_ascii_lowercase();

            // Unverified OpenAI orgs reject `reasoning.summary: "auto"` with HTTP 400; retry cleanly
            // without `summary` while preserving `reasoning.effort`.
            let retried = if status.as_u16() == 400
                && (err_lower.contains("verified") || err_lower.contains("reasoning.summary"))
                && let Some(reasoning) = body.get_mut("reasoning").and_then(Value::as_object_mut)
                && reasoning.remove("summary").is_some()
            {
                let next_resp = tokio::select! {
                    () = cancel.cancelled() => return Err(ProviderError::Cancelled),
                    res = send_request(&body) => res?,
                };
                if next_resp.status().is_success() {
                    Some(next_resp)
                } else {
                    status = next_resp.status();
                    retry_after_ms = parse_retry_after_ms(next_resp.headers());
                    should_retry = parse_should_retry(next_resp.headers());
                    err_body = next_resp.text().await.unwrap_or_default();
                    None
                }
            } else {
                None
            };

            if let Some(ok_resp) = retried {
                ok_resp
            } else {
                let err_lower_after = err_body.to_ascii_lowercase();
                let is_official =
                    detect_endpoint_kind(Some(&self.base_url)) == EndpointKind::OpenAiOfficial;
                let endpoint_unsupported = !is_official
                    && (matches!(status.as_u16(), 404 | 405 | 501)
                        || (status.as_u16() == 400
                            && (err_lower_after.contains("not found")
                                || err_lower_after.contains("unsupported")
                                || err_lower_after.contains("unknown path"))
                            && err_lower_after.contains("responses")));
                if endpoint_unsupported {
                    let chat_fallback = OpenAiChatProvider::new(
                        self.provider_id.clone(),
                        self.base_url.clone(),
                        self.api_key.clone(),
                        self.extra_headers.clone(),
                        self.client.clone(),
                    );
                    return chat_fallback.stream(request, tx, cancel).await;
                }
                return Err(ProviderError::HttpStatus {
                    provider_id: self.provider_id.clone(),
                    status: status.as_u16(),
                    body: err_body,
                    retry_after_ms,
                    should_retry,
                });
            }
        };

        let mut parser = SseParser::new();
        let mut calls: BTreeMap<String, PendingFunctionCall> = BTreeMap::new();
        let mut emitted_any_tool = false;
        let mut finish_reason: Option<String> = None;
        let mut byte_stream = resp.bytes_stream();
        let idle_timeout = stream_idle_timeout();

        while let Some(bytes) =
            next_stream_chunk(&mut byte_stream, &cancel, &self.provider_id, idle_timeout).await?
        {
            for frame in parser.push(&bytes) {
                handle_responses_frame(
                    &self.provider_id,
                    frame.event.as_deref(),
                    &frame.data,
                    &mut calls,
                    &mut emitted_any_tool,
                    &mut finish_reason,
                    &tx,
                )
                .await?;
            }
        }
        for frame in parser.finish() {
            handle_responses_frame(
                &self.provider_id,
                frame.event.as_deref(),
                &frame.data,
                &mut calls,
                &mut emitted_any_tool,
                &mut finish_reason,
                &tx,
            )
            .await?;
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
            finish_reason.unwrap_or_else(|| "stop".to_owned())
        };
        let _ = tx.send(Ok(StreamChunk::Finish { reason })).await;
        Ok(())
    }
}

fn is_reasoning_responses_model(model_id: &str) -> bool {
    let lower = model_id.to_ascii_lowercase();
    lower.contains("gpt-5")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
        || lower.contains("/o1")
        || lower.contains("/o3")
        || lower.contains("/o4")
}

async fn emit_responses_usage(val: &Value, tx: &mpsc::Sender<ProviderResult<StreamChunk>>) {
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

async fn handle_responses_frame(
    provider_id: &str,
    event_name: Option<&str>,
    raw_data: &str,
    calls: &mut BTreeMap<String, PendingFunctionCall>,
    emitted_any_tool: &mut bool,
    finish_reason: &mut Option<String>,
    tx: &mpsc::Sender<ProviderResult<StreamChunk>>,
) -> ProviderResult<()> {
    let trimmed = raw_data.trim();
    if trimmed.is_empty() || trimmed == "[DONE]" {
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
        "error" | "response.failed" => {
            let err_obj = val
                .get("error")
                .or_else(|| val.get("response").and_then(|r| r.get("error")))
                .unwrap_or(&val);
            let msg = err_obj
                .get("message")
                .and_then(Value::as_str)
                .map_or_else(|| err_obj.to_string(), ToOwned::to_owned);
            let code = err_obj
                .get("code")
                .or_else(|| err_obj.get("type"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let (status, should_retry) = match code {
                "rate_limit_exceeded" | "rate_limit_error" => (429, None),
                "insufficient_quota" | "billing_hard_limit_reached" => (429, Some(false)),
                "authentication_error" | "invalid_api_key" => (401, Some(false)),
                "permission_error" | "forbidden" => (403, Some(false)),
                "not_found" | "model_not_found" => (404, Some(false)),
                "invalid_request_error"
                | "context_length_exceeded"
                | "content_policy_violation"
                | "invalid_prompt" => (400, Some(false)),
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
        "response.output_item.done" => {
            if let Some(item) = val.get("item") {
                match item.get("type").and_then(Value::as_str) {
                    Some("reasoning") => {
                        if let Some(enc) = item
                            .get("encrypted_content")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            let item_id =
                                item.get("id").and_then(Value::as_str).unwrap_or_default();
                            let _ = tx
                                .send(Ok(StreamChunk::ReasoningMetadata(json!({
                                    "encryptedContent": enc,
                                    "itemId": item_id,
                                }))))
                                .await;
                        }
                    }
                    Some("function_call") => {
                        let key = item
                            .get("id")
                            .or_else(|| item.get("call_id"))
                            .and_then(Value::as_str)
                            .unwrap_or("call_0")
                            .to_owned();
                        let entry = calls.entry(key.clone()).or_default();
                        if let Some(cid) = item.get("call_id").and_then(Value::as_str) {
                            cid.clone_into(&mut entry.call_id);
                        }
                        if let Some(name) = item.get("name").and_then(Value::as_str) {
                            name.clone_into(&mut entry.name);
                        }
                        if let Some(args) = item.get("arguments").and_then(Value::as_str)
                            && !args.is_empty()
                        {
                            args.clone_into(&mut entry.arguments_raw);
                        }
                        if !entry.emitted && !entry.name.is_empty() {
                            entry.emitted = true;
                            *emitted_any_tool = true;
                            let id = if entry.call_id.is_empty() {
                                key
                            } else {
                                entry.call_id.clone()
                            };
                            let arguments = serde_json::from_str(&entry.arguments_raw)
                                .unwrap_or_else(|_| json!({}));
                            let _ = tx
                                .send(Ok(StreamChunk::ToolCall {
                                    id,
                                    name: entry.name.clone(),
                                    arguments,
                                }))
                                .await;
                        }
                    }
                    _ => {}
                }
            }
        }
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
                if let Some(args) = item.get("arguments").and_then(Value::as_str)
                    && !args.is_empty()
                {
                    args.clone_into(&mut entry.arguments_raw);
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
            emit_responses_usage(&val, tx).await;
        }
        "response.incomplete" => {
            emit_responses_usage(&val, tx).await;
            let incomplete_reason = val
                .get("response")
                .and_then(|r| r.get("incomplete_details"))
                .and_then(|d| d.get("reason"))
                .and_then(Value::as_str);
            if incomplete_reason == Some("max_output_tokens") {
                *finish_reason = Some("length".to_owned());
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
            response_format: None,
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
