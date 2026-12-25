//! Google Gemini streaming protocol (`models/{model}:streamGenerateContent?alt=sse`).
//!
//! Supports thought parts (`thought: true`), function calling (`functionCall`/`functionResponse`),
//! inline image data (`inlineData`), and `usageMetadata` (including thinking & cached tokens).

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

/// Google Gemini HTTP SSE client.
#[derive(Debug, Clone)]
pub struct GeminiProvider {
    provider_id: String,
    base_url: String,
    api_key: String,
    extra_headers: BTreeMap<String, String>,
    client: reqwest::Client,
}

impl GeminiProvider {
    /// Creates a new Google Gemini provider client.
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
            base_url: protocol_base_url(&base_url.into(), ProviderProtocol::Gemini),
            api_key: api_key.into(),
            extra_headers,
            client,
        }
    }
}

fn build_gemini_body(request: &ChatRequest) -> Value {
    let mut contents = Vec::new();
    for msg in &request.messages {
        match msg {
            ChatMessage::User(parts) => {
                let gparts = parts
                    .iter()
                    .map(|p| match p {
                        UserContentPart::Text(t) => json!({ "text": t }),
                        UserContentPart::ImageBase64 { mime, data } => json!({
                            "inlineData": { "mimeType": mime, "data": data }
                        }),
                    })
                    .collect::<Vec<_>>();
                contents.push(json!({ "role": "user", "parts": gparts }));
            }
            ChatMessage::Assistant(blocks) => {
                let gparts = blocks
                    .iter()
                    .filter_map(|block| match block {
                        AssistantMessageBlock::Text(t) if !t.is_empty() => {
                            Some(json!({ "text": t }))
                        }
                        AssistantMessageBlock::Text(_) | AssistantMessageBlock::Reasoning(_) => {
                            None
                        }
                        AssistantMessageBlock::ToolCall {
                            name, arguments, ..
                        } => Some(json!({
                            "functionCall": {
                                "name": name,
                                "args": arguments,
                            }
                        })),
                    })
                    .collect::<Vec<_>>();
                if !gparts.is_empty() {
                    contents.push(json!({ "role": "model", "parts": gparts }));
                }
            }
            ChatMessage::ToolResult {
                name,
                content,
                is_error,
                ..
            } => {
                contents.push(json!({
                    "role": "user",
                    "parts": [{
                        "functionResponse": {
                            "name": name,
                            "response": {
                                "output": content,
                                "is_error": is_error,
                            }
                        }
                    }]
                }));
            }
        }
    }

    let mut body = serde_json::Map::new();
    body.insert("contents".to_owned(), Value::Array(contents));

    let system = request
        .system
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    if !system.is_empty() {
        body.insert(
            "systemInstruction".to_owned(),
            json!({ "parts": [{ "text": system }] }),
        );
    }

    let mut gen_cfg = serde_json::Map::new();
    if let Some(max_tokens) = request.max_tokens {
        gen_cfg.insert("maxOutputTokens".to_owned(), Value::from(max_tokens));
    }
    if let Some(temp) = request.temperature {
        gen_cfg.insert("temperature".to_owned(), Value::from(temp));
    }
    if !gen_cfg.is_empty() {
        body.insert("generationConfig".to_owned(), Value::Object(gen_cfg));
    }

    if !request.tools.is_empty() {
        let decls = request
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                })
            })
            .collect::<Vec<_>>();
        body.insert(
            "tools".to_owned(),
            json!([{ "functionDeclarations": decls }]),
        );
    }

    Value::Object(body)
}

#[async_trait]
impl LlmProvider for GeminiProvider {
    async fn stream(
        &self,
        request: ChatRequest,
        tx: mpsc::Sender<ProviderResult<StreamChunk>>,
        cancel: CancellationToken,
    ) -> ProviderResult<()> {
        let model_path = if request.model.id.starts_with("models/") {
            request.model.id.clone()
        } else {
            format!("models/{}", request.model.id)
        };
        let url = format!(
            "{}/{model_path}:streamGenerateContent?alt=sse",
            self.base_url
        );
        let body = build_gemini_body(&request);

        let mut builder = self.client.post(&url).json(&body);
        if !self.api_key.trim().is_empty() {
            builder = builder.header("x-goog-api-key", self.api_key.trim());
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
        let mut tool_counter: usize = 0;
        let mut emitted_tool = false;
        let mut finish_reason: Option<String> = None;
        let mut byte_stream = resp.bytes_stream();
        let idle_timeout = stream_idle_timeout();

        while let Some(bytes) =
            next_stream_chunk(&mut byte_stream, &cancel, &self.provider_id, idle_timeout).await?
        {
            for frame in parser.push(&bytes) {
                handle_gemini_frame(
                    &frame.data,
                    &mut tool_counter,
                    &mut emitted_tool,
                    &mut finish_reason,
                    &tx,
                )
                .await;
            }
        }
        for frame in parser.finish() {
            handle_gemini_frame(
                &frame.data,
                &mut tool_counter,
                &mut emitted_tool,
                &mut finish_reason,
                &tx,
            )
            .await;
        }

        let reason = match finish_reason.as_deref() {
            Some("MAX_TOKENS") => "length".to_owned(),
            _ if emitted_tool => "tool-calls".to_owned(),
            _ => "stop".to_owned(),
        };
        let _ = tx.send(Ok(StreamChunk::Finish { reason })).await;
        Ok(())
    }
}

async fn handle_gemini_frame(
    raw_data: &str,
    tool_counter: &mut usize,
    emitted_tool: &mut bool,
    finish_reason: &mut Option<String>,
    tx: &mpsc::Sender<ProviderResult<StreamChunk>>,
) {
    let trimmed = raw_data.trim();
    if trimmed.is_empty() || trimmed == "[DONE]" {
        return;
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return;
    };

    if let Some(usage) = val.get("usageMetadata").and_then(Value::as_object) {
        let input = usage
            .get("promptTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let output = usage
            .get("candidatesTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let reasoning = usage
            .get("thoughtsTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cache_read = usage
            .get("cachedContentTokenCount")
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

    let Some(candidate) = val
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
    else {
        return;
    };

    if let Some(reason) = candidate.get("finishReason").and_then(Value::as_str) {
        *finish_reason = Some(reason.to_owned());
    }

    if let Some(parts) = candidate
        .get("content")
        .and_then(|c| c.get("parts"))
        .and_then(Value::as_array)
    {
        for part in parts {
            let is_thought = part
                .get("thought")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(text) = part.get("text").and_then(Value::as_str)
                && !text.is_empty()
            {
                if is_thought {
                    let _ = tx
                        .send(Ok(StreamChunk::ReasoningDelta(text.to_owned())))
                        .await;
                } else {
                    let _ = tx.send(Ok(StreamChunk::TextDelta(text.to_owned()))).await;
                }
            }
            if let Some(fc) = part.get("functionCall")
                && let Some(name) = fc.get("name").and_then(Value::as_str)
            {
                *emitted_tool = true;
                let id = fc
                    .get("id")
                    .and_then(Value::as_str)
                    .map_or_else(|| format!("gemini_call_{tool_counter}"), ToOwned::to_owned);
                *tool_counter += 1;
                let arguments = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                let _ = tx
                    .send(Ok(StreamChunk::ToolCall {
                        id,
                        name: name.to_owned(),
                        arguments,
                    }))
                    .await;
            }
        }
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
    async fn streams_gemini_thought_text_function_call_and_usage() {
        let app = Router::new().route(
            "/v1beta/models/gemini-2.5-pro:streamGenerateContent",
            post(|| async {
                let sse = concat!(
                    "data: {\"candidates\":[{\"content\":{\"parts\":[{\"thought\":true,\"text\":\"reasoning\"},{\"text\":\"hello gemini\"}]}}]}\n\n",
                    "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"glob\",\"args\":{\"pattern\":\"*.rs\"}}}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":14,\"candidatesTokenCount\":7,\"thoughtsTokenCount\":3,\"cachedContentTokenCount\":2}}\n\n"
                );
                ([("content-type", "text/event-stream")], sse).into_response()
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let provider = GeminiProvider::new(
            "google",
            format!("http://{addr}/v1beta"),
            "AIza-test",
            BTreeMap::new(),
            reqwest::Client::new(),
        );
        let (tx, mut rx) = mpsc::channel(32);
        let req = ChatRequest {
            model: ModelRef {
                id: "gemini-2.5-pro".into(),
                provider_id: "google".into(),
                variant: None,
            },
            system: vec!["System".into()],
            messages: vec![ChatMessage::User(vec![UserContentPart::Text(
                "find rust files".into(),
            )])],
            tools: Vec::new(),
            max_tokens: None,
            temperature: None,
            cwd: PathBuf::from("/tmp"),
            session_id: "ses_g".into(),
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
        assert!(chunks.contains(&StreamChunk::ReasoningDelta("reasoning".into())));
        assert!(chunks.contains(&StreamChunk::TextDelta("hello gemini".into())));
        assert!(chunks.contains(&StreamChunk::ToolCall {
            id: "gemini_call_0".into(),
            name: "glob".into(),
            arguments: json!({ "pattern": "*.rs" }),
        }));
        assert!(chunks.contains(&StreamChunk::Usage(TokenUsage {
            input: 14,
            output: 7,
            reasoning: 3,
            cache: TokenCacheUsage { read: 2, write: 0 },
        })));
    }
}
