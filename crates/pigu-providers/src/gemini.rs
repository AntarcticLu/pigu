//! Google Gemini streaming protocol (`models/{model}:streamGenerateContent?alt=sse`).
//!
//! Supports thought parts (`thought: true`), function calling (`functionCall`/`functionResponse`),
//! inline image data (`inlineData`), and `usageMetadata` (including thinking & cached tokens).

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

const SKIP_THOUGHT_SIGNATURE: &str = "skip_thought_signature_validator";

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
    let mut pending_fn_responses: Vec<Value> = Vec::new();
    let flush_fn_responses = |out: &mut Vec<Value>, pending: &mut Vec<Value>| {
        if !pending.is_empty() {
            out.push(json!({ "role": "user", "parts": std::mem::take(pending) }));
        }
    };

    let include_fn_call_id = !is_gemini_v1_or_v2(&request.model.id);

    for msg in &request.messages {
        match msg {
            ChatMessage::ToolResult {
                tool_call_id,
                name,
                content,
                is_error,
            } => {
                let mut resp_obj = json!({
                    "name": name,
                    "response": {
                        "output": content,
                        "is_error": is_error,
                    }
                });
                if include_fn_call_id
                    && !tool_call_id.is_empty()
                    && let Some(map) = resp_obj.as_object_mut()
                {
                    map.insert("id".to_owned(), Value::String(tool_call_id.clone()));
                }
                pending_fn_responses.push(json!({ "functionResponse": resp_obj }));
            }
            ChatMessage::User(parts) => {
                // Keep functionResponse parts in their own pure user turn (Gemini rejects
                // mixing functionResponse and text/inlineData in a single content entry).
                flush_fn_responses(&mut contents, &mut pending_fn_responses);
                let mut gparts = Vec::new();
                for p in parts {
                    match p {
                        UserContentPart::Text(t) => gparts.push(json!({ "text": t })),
                        UserContentPart::ImageBase64 { mime, data }
                        | UserContentPart::FileBase64 { mime, data, .. } => {
                            gparts.push(json!({
                                "inlineData": { "mimeType": mime, "data": data }
                            }));
                        }
                    }
                }
                if gparts.is_empty() {
                    continue;
                }
                // Merge consecutive non-functionResponse user turns into one user entry.
                let can_merge_prev = contents.last().is_some_and(|prev| {
                    prev.get("role").and_then(Value::as_str) == Some("user")
                        && prev
                            .get("parts")
                            .and_then(Value::as_array)
                            .is_some_and(|arr| {
                                !arr.iter().any(|p| p.get("functionResponse").is_some())
                            })
                });
                if can_merge_prev
                    && let Some(prev_parts) = contents
                        .last_mut()
                        .and_then(|prev| prev.get_mut("parts"))
                        .and_then(Value::as_array_mut)
                {
                    prev_parts.extend(gparts);
                } else {
                    contents.push(json!({ "role": "user", "parts": gparts }));
                }
            }
            ChatMessage::Assistant(blocks) => {
                flush_fn_responses(&mut contents, &mut pending_fn_responses);
                let mut step_thought_sig: Option<String> = None;
                let mut gparts = Vec::new();
                for block in blocks {
                    match block {
                        AssistantMessageBlock::Text(t) if !t.is_empty() => {
                            gparts.push(json!({ "text": t }));
                        }
                        AssistantMessageBlock::ReasoningNative { text, native } => {
                            if let Some(sig) = native
                                .get("thoughtSignature")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                step_thought_sig = Some(sig.to_owned());
                                if !text.is_empty() {
                                    gparts.push(json!({
                                        "thought": true,
                                        "text": text,
                                        "thoughtSignature": sig,
                                    }));
                                }
                            }
                        }
                        AssistantMessageBlock::Text(_) | AssistantMessageBlock::Reasoning(_) => {}
                        AssistantMessageBlock::ToolCall {
                            id,
                            name,
                            arguments,
                        } => {
                            let mut fc = json!({
                                "name": name,
                                "args": arguments,
                            });
                            if include_fn_call_id
                                && !id.is_empty()
                                && let Some(map) = fc.as_object_mut()
                            {
                                map.insert("id".to_owned(), Value::String(id.clone()));
                            }
                            let sig = step_thought_sig
                                .as_deref()
                                .unwrap_or(SKIP_THOUGHT_SIGNATURE);
                            gparts.push(json!({
                                "functionCall": fc,
                                "thoughtSignature": sig,
                            }));
                        }
                    }
                }
                if !gparts.is_empty() {
                    contents.push(json!({ "role": "model", "parts": gparts }));
                }
            }
        }
    }
    flush_fn_responses(&mut contents, &mut pending_fn_responses);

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
    if let Some(variant) = request
        .model
        .variant
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("default"))
    {
        apply_gemini_thinking_variant(&mut gen_cfg, &request.model.id, variant);
    }
    if let Some(ref fmt) = request.response_format {
        match fmt {
            ResponseFormat::Text => {}
            ResponseFormat::JsonObject => {
                gen_cfg.insert(
                    "responseMimeType".to_owned(),
                    Value::String("application/json".to_owned()),
                );
            }
            ResponseFormat::JsonSchema { schema, .. } => {
                gen_cfg.insert(
                    "responseMimeType".to_owned(),
                    Value::String("application/json".to_owned()),
                );
                gen_cfg.insert(
                    "responseSchema".to_owned(),
                    sanitize_tool_schema(schema, ProviderProtocol::Gemini),
                );
            }
        }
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
                    "parametersJsonSchema": sanitize_tool_schema(&t.parameters, ProviderProtocol::Gemini),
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

fn is_gemini_v1_or_v2(model_id: &str) -> bool {
    let lower = model_id.to_ascii_lowercase();
    lower.contains("gemini-1") || lower.contains("gemini-2") || lower.contains("gemini-live-2")
}

fn apply_gemini_thinking_variant(
    gen_cfg: &mut serde_json::Map<String, Value>,
    model_id: &str,
    variant: &str,
) {
    let lower = variant.to_ascii_lowercase();
    let lower_model = model_id.to_ascii_lowercase();
    let is_2_5 = lower_model.contains("2.5") || lower_model.contains("2-5");
    if lower == "none" {
        if is_2_5 {
            // Gemini 2.5 Pro enforces minimum thinkingBudget >= 128; Flash accepts 0.
            let min_budget = if lower_model.contains("pro") { 128 } else { 0 };
            gen_cfg.insert(
                "thinkingConfig".to_owned(),
                json!({ "includeThoughts": false, "thinkingBudget": min_budget }),
            );
        } else {
            gen_cfg.insert(
                "thinkingConfig".to_owned(),
                json!({ "includeThoughts": false, "thinkingLevel": "LOW" }),
            );
        }
        return;
    }
    if !matches!(
        lower.as_str(),
        "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
    ) {
        return;
    }
    if is_2_5 {
        let budget: u32 = match lower.as_str() {
            "minimal" | "low" => 2_048,
            "medium" => 8_192,
            _ => 24_576,
        };
        gen_cfg.insert(
            "thinkingConfig".to_owned(),
            json!({ "includeThoughts": true, "thinkingBudget": budget }),
        );
    } else {
        let level = match lower.as_str() {
            "minimal" | "low" => "LOW",
            "medium" => "MEDIUM",
            _ => "HIGH",
        };
        gen_cfg.insert(
            "thinkingConfig".to_owned(),
            json!({ "includeThoughts": true, "thinkingLevel": level }),
        );
    }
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
                    &self.provider_id,
                    &frame.data,
                    &mut tool_counter,
                    &mut emitted_tool,
                    &mut finish_reason,
                    &tx,
                )
                .await?;
            }
        }
        for frame in parser.finish() {
            handle_gemini_frame(
                &self.provider_id,
                &frame.data,
                &mut tool_counter,
                &mut emitted_tool,
                &mut finish_reason,
                &tx,
            )
            .await?;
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
    provider_id: &str,
    raw_data: &str,
    tool_counter: &mut usize,
    emitted_tool: &mut bool,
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

    if let Some(err_val) = val.get("error").filter(|e| !e.is_null()) {
        let status = err_val
            .get("code")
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
    if let Some(block_reason) = val
        .get("promptFeedback")
        .and_then(|f| f.get("blockReason"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Err(ProviderError::HttpStatus {
            provider_id: provider_id.to_owned(),
            status: 400,
            body: format!("Gemini blocked prompt: {block_reason}"),
            retry_after_ms: None,
            should_retry: Some(false),
        });
    }

    if let Some(usage) = val.get("usageMetadata").and_then(Value::as_object) {
        let prompt_tokens = usage
            .get("promptTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let tool_prompt_tokens = usage
            .get("toolUsePromptTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let input = prompt_tokens.saturating_add(tool_prompt_tokens);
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
        return Ok(());
    };

    if let Some(reason) = candidate.get("finishReason").and_then(Value::as_str) {
        if reason == "MALFORMED_FUNCTION_CALL" {
            return Err(ProviderError::HttpStatus {
                provider_id: provider_id.to_owned(),
                status: 502,
                body: "Gemini returned MALFORMED_FUNCTION_CALL".to_owned(),
                retry_after_ms: None,
                should_retry: Some(true),
            });
        }
        *finish_reason = Some(reason.to_owned());
    }

    if let Some(parts) = candidate
        .get("content")
        .and_then(|c| c.get("parts"))
        .and_then(Value::as_array)
    {
        for part in parts {
            if let Some(sig) = part
                .get("thoughtSignature")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let _ = tx
                    .send(Ok(StreamChunk::ReasoningMetadata(json!({
                        "thoughtSignature": sig
                    }))))
                    .await;
            }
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
                    .filter(|s| !s.is_empty())
                    .map_or_else(
                        || {
                            format!(
                                "gemini_call_{}_{}",
                                uuid::Uuid::new_v4().simple(),
                                tool_counter
                            )
                        },
                        ToOwned::to_owned,
                    );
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
            response_format: None,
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
        assert!(chunks.iter().any(|chunk| matches!(
            chunk,
            StreamChunk::ToolCall { id, name, arguments }
                if id.starts_with("gemini_call_")
                    && name == "glob"
                    && arguments == &json!({ "pattern": "*.rs" })
        )));
        assert!(chunks.contains(&StreamChunk::Usage(TokenUsage {
            input: 14,
            output: 7,
            reasoning: 3,
            cache: TokenCacheUsage { read: 2, write: 0 },
        })));
    }
}
