//! Phase 2 Axum HTTP & SSE handlers: real-time event stream, sessions, inbox, messages,
//! providers, models, agents, permissions, forms, MCP servers, and voice transcription.

use std::collections::{BTreeMap, HashSet};
use std::convert::Infallible;
use std::time::Duration;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use futures_util::Stream;
use pigu_core::SessionEngine;
use pigu_db::SessionListFilter;
use pigu_providers::multimodal::{TranscribeRequest, transcribe_audio};
use pigu_schema::api::{ApiErrorBody, LocationResponse};
use pigu_schema::event::{ServerEvent, event_types};
use pigu_schema::form::{FormCreateInput, FormReplyInput};
use pigu_schema::mcp::McpAddInput;
use pigu_schema::permission::{
    PermissionCreateInput, PermissionReplyInput, PermissionSavedUpdateInput,
};
use pigu_schema::provider::ModelRef;
use pigu_schema::session::{
    ListCursor, PaginatedResponse, SessionCompactInput, SessionCreateInput, SessionForkInput,
    SessionInboxUpdateInput, SessionPromptInput, SessionRevertStageInput, SessionSyntheticInput,
    SessionUpdateInput,
};
use pigu_schema::voice::{VoiceSessionInput, VoiceTransportInfo};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::error::ApiError;
use crate::state::PiguServerState;

fn require_engine(state: &PiguServerState) -> Result<&SessionEngine, ApiError> {
    state.engine().ok_or_else(|| {
        ApiError::unavailable(
            "pigu-core",
            "SessionEngine is unavailable in Phase 1 stateless Strangler-Fig mode",
        )
    })
}

fn percent_decode_header_dir(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0_usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
            && let (Ok(hb), Ok(lb)) = (u8::try_from(h), u8::try_from(l))
        {
            out.push((hb << 4) | lb);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn resolve_location_directory(
    state: &PiguServerState,
    raw_query: Option<&str>,
    headers: &HeaderMap,
) -> String {
    if let Some(q) = raw_query {
        for pair in q.split('&') {
            if let Some((k, v)) = pair.split_once('=')
                && (k == "location[directory]"
                    || k == "location%5Bdirectory%5D"
                    || k == "directory")
            {
                let decoded = url::form_urlencoded::parse(format!("x={v}").as_bytes())
                    .next()
                    .map(|(_, val)| val.into_owned())
                    .unwrap_or_default();
                if !decoded.trim().is_empty() {
                    return pigu_pty::fs::strip_windows_verbatim_str(decoded.trim());
                }
            }
        }
    }
    if let Some(hdr) = headers
        .get("x-pigu-directory")
        .or_else(|| headers.get("x-opencode-directory"))
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.trim().is_empty())
    {
        let decoded = percent_decode_header_dir(hdr.trim());
        return pigu_pty::fs::strip_windows_verbatim_str(decoded.trim());
    }
    pigu_pty::fs::strip_windows_verbatim_str(
        &state.config().default_directory.display().to_string(),
    )
}

// ---------------------------------------------------------------------------
// 1. Real-time SSE Event Stream (`GET /api/event`)
// ---------------------------------------------------------------------------

/// Query parameters for `GET /api/event`.
#[derive(Debug, Default, Deserialize)]
pub struct EventSubscribeQuery {
    /// Optional comma-separated event type filter (e.g. `session.text.delta,permission.asked`).
    #[serde(default)]
    pub types: Option<String>,
}

/// `GET /api/event`: Server-Sent Events stream publishing `server.connected` followed by live events.
pub async fn event_subscribe(
    State(state): State<PiguServerState>,
    Query(query): Query<EventSubscribeQuery>,
) -> Result<
    (
        HeaderMap,
        Sse<impl Stream<Item = Result<SseEvent, Infallible>>>,
    ),
    ApiError,
> {
    let engine = require_engine(&state)?;
    let bus = engine.bus().clone();
    let allowed: Option<HashSet<String>> = query.types.map(|raw| {
        raw.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    });

    let rx = bus.subscribe();
    let connected = ServerEvent {
        id: bus.next_event_id(),
        event_type: event_types::SERVER_CONNECTED.to_owned(),
        created: None,
        location: None,
        metadata: None,
        data: json!({}),
    };

    let stream = sse_event_stream(connected, allowed, rx);

    let mut headers = HeaderMap::new();
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-cache, no-transform"),
    );
    headers.insert(
        axum::http::header::HeaderName::from_static("x-accel-buffering"),
        axum::http::HeaderValue::from_static("no"),
    );
    headers.insert(
        axum::http::header::X_CONTENT_TYPE_OPTIONS,
        axum::http::HeaderValue::from_static("nosniff"),
    );

    let sse = Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("heartbeat"),
    );
    Ok((headers, sse))
}

fn sse_event_stream(
    initial: ServerEvent,
    allowed: Option<HashSet<String>>,
    mut bus_rx: tokio::sync::broadcast::Receiver<ServerEvent>,
) -> impl Stream<Item = Result<SseEvent, Infallible>> {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<SseEvent, Infallible>>(128);
    tokio::spawn(async move {
        if let Ok(json_str) = serde_json::to_string(&initial)
            && tx
                .send(Ok(SseEvent::default().data(json_str)))
                .await
                .is_err()
        {
            return;
        }
        loop {
            match bus_rx.recv().await {
                Ok(ev) => {
                    if let Some(filter) = &allowed
                        && !filter.is_empty()
                        && !filter.contains(&ev.event_type)
                    {
                        continue;
                    }
                    if let Ok(json_str) = serde_json::to_string(&ev)
                        && tx
                            .send(Ok(SseEvent::default().data(json_str)))
                            .await
                            .is_err()
                    {
                        break;
                    }
                }
                Err(RecvError::Lagged(skipped)) => {
                    tracing::warn!(
                        skipped,
                        "SSE subscriber lagged behind broadcast bus; closing stream to trigger client resync"
                    );
                    break;
                }
                Err(RecvError::Closed) => break,
            }
        }
    });

    futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    })
}

// ---------------------------------------------------------------------------
// 2. Providers, Models, and Agents (wire-projected for SolidJS desktop client)
// ---------------------------------------------------------------------------

fn to_wire_provider(p: &pigu_schema::provider::ProviderInfo) -> Value {
    let activation = if p.available { "enabled" } else { "disabled" };
    let package = if p.source == "native-cli" {
        "pigu-native-cli"
    } else {
        "@opencode/ai/providers/openai-compatible"
    };
    let mut settings = serde_json::Map::new();
    if let Some(url) = p.base_url.as_deref().filter(|s| !s.trim().is_empty()) {
        settings.insert("baseURL".to_owned(), Value::String(url.to_owned()));
    }
    json!({
        "id": p.id,
        "name": p.name,
        "integrationID": p.id,
        "activation": activation,
        "package": package,
        "settings": Value::Object(settings),
        "headers": {},
        "body": {},
        "available": p.available,
        "source": p.source,
    })
}

fn protocol_wire_package(
    protocol: Option<pigu_schema::provider::ProviderProtocol>,
) -> &'static str {
    match protocol {
        Some(pigu_schema::provider::ProviderProtocol::Anthropic) => {
            "@opencode/ai/providers/anthropic-compatible"
        }
        Some(pigu_schema::provider::ProviderProtocol::Gemini) => "@opencode/ai/providers/google",
        Some(pigu_schema::provider::ProviderProtocol::OpenAiResponses) => {
            "@opencode/ai/providers/openai-compatible-responses"
        }
        Some(pigu_schema::provider::ProviderProtocol::NativeCli) => "pigu-native-cli",
        Some(pigu_schema::provider::ProviderProtocol::OpenAiChat) | None => {
            "@opencode/ai/providers/openai-compatible"
        }
    }
}

fn to_wire_model(m: &pigu_schema::provider::ModelInfo) -> Value {
    let variants: Vec<Value> = m.variants.iter().map(|v| json!({ "id": v })).collect();
    let status = match m.status.as_str() {
        "alpha" | "beta" | "deprecated" | "active" => m.status.as_str(),
        _ => "active",
    };
    let mut settings = serde_json::Map::new();
    if let Some(proto) = m.protocol
        && proto != pigu_schema::provider::ProviderProtocol::NativeCli
    {
        settings.insert(
            "piguProtocol".to_owned(),
            Value::String(proto.as_str().to_owned()),
        );
    }
    if let Some(modality) = m.modality
        && let Ok(val) = serde_json::to_value(modality)
    {
        settings.insert("piguModality".to_owned(), val);
    }
    if let Some(url) = m.base_url.as_deref().filter(|s| !s.trim().is_empty()) {
        settings.insert("baseURL".to_owned(), Value::String(url.to_owned()));
    }

    let mut limit = json!({
        "context": m.limit.context,
        "output": m.limit.output,
    });
    if let (Some(input_limit), Some(obj)) = (m.limit.input, limit.as_object_mut()) {
        obj.insert("input".to_owned(), Value::from(input_limit));
    }

    let mut model_obj = json!({
        "id": m.id,
        "modelID": m.id,
        "providerID": m.provider_id,
        "name": m.name,
        "type": if m.model_type.is_empty() { "chat" } else { m.model_type.as_str() },
        "package": protocol_wire_package(m.protocol),
        "settings": Value::Object(settings),
        "capabilities": {
            "tools": m.capabilities.toolcall,
            "reasoning": m.capabilities.reasoning,
            "attachment": m.capabilities.attachment,
            "input": m.capabilities.input,
            "output": m.capabilities.output,
        },
        "variants": variants,
        "time": { "released": 0 },
        "cost": [{
            "input": m.cost.input,
            "output": m.cost.output,
            "cache": {
                "read": m.cost.cache_read,
                "write": m.cost.cache_write,
            }
        }],
        "status": status,
        "enabled": true,
        "limit": limit,
    });
    if m.protocol == Some(pigu_schema::provider::ProviderProtocol::OpenAiChat)
        && pigu_providers::multimodal::model_needs_reasoning_content(&m.id)
        && let Some(obj) = model_obj.as_object_mut()
    {
        obj.insert(
            "compatibility".to_owned(),
            json!({
                "reasoningField": "reasoning_content",
                "requireReasoning": true,
            }),
        );
    }
    model_obj
}

fn to_wire_agent(a: &pigu_schema::provider::AgentInfo) -> Value {
    let permissions: Vec<Value> = a
        .permissions
        .iter()
        .map(|r| {
            let effect = match r.decision {
                pigu_schema::permission::PermissionDecision::Allow => "allow",
                pigu_schema::permission::PermissionDecision::Deny => "deny",
                pigu_schema::permission::PermissionDecision::Ask => "ask",
            };
            json!({
                "action": r.action,
                "resource": r.pattern,
                "effect": effect,
            })
        })
        .collect();
    let mut obj = json!({
        "id": a.id,
        "name": a.name,
        "request": { "settings": {}, "headers": {}, "body": {} },
        "mode": a.mode,
        "native": a.native,
        "hidden": a.hidden,
        "permissions": permissions,
    });
    if let Some(map) = obj.as_object_mut() {
        if let Some(model) = &a.model
            && let Ok(val) = serde_json::to_value(model)
        {
            map.insert("model".to_owned(), val);
        }
        if let Some(sys) = &a.prompt {
            map.insert("system".to_owned(), Value::String(sys.clone()));
            map.insert("prompt".to_owned(), Value::String(sys.clone()));
        }
        if let Some(desc) = &a.description {
            map.insert("description".to_owned(), Value::String(desc.clone()));
        }
        if let Some(steps) = a.steps {
            map.insert("steps".to_owned(), Value::from(steps));
        }
    }
    obj
}

/// `GET /api/provider`
pub async fn provider_list(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    raw_uri: axum::http::Uri,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let dir = resolve_location_directory(&state, raw_uri.query(), &headers);
    let providers: Vec<Value> = engine
        .providers()
        .list_providers()
        .iter()
        .map(to_wire_provider)
        .collect();
    Ok(Json(LocationResponse::new(dir, providers)))
}

/// `GET /api/provider/{provider_id}`
pub async fn provider_get(
    State(state): State<PiguServerState>,
    Path(provider_id): Path<String>,
    headers: HeaderMap,
    raw_uri: axum::http::Uri,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let dir = resolve_location_directory(&state, raw_uri.query(), &headers);
    let provider = engine
        .providers()
        .get_provider(&provider_id)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                ApiErrorBody::ProviderNotFoundError {
                    message: format!("Provider not found: {provider_id}"),
                    provider_id,
                },
            )
        })?;
    Ok(Json(LocationResponse::new(
        dir,
        to_wire_provider(&provider),
    )))
}

/// Query params for `GET /api/model`.
#[derive(Debug, Default, Deserialize)]
pub struct ModelListQuery {
    /// Optional comma-separated model types filter (`chat`, `voice`, etc.).
    #[serde(default)]
    pub types: Option<String>,
}

/// `GET /api/model`
pub async fn model_list(
    State(state): State<PiguServerState>,
    Query(query): Query<ModelListQuery>,
    headers: HeaderMap,
    raw_uri: axum::http::Uri,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let dir = resolve_location_directory(&state, raw_uri.query(), &headers);
    let filter: Option<Vec<String>> = query.types.map(|raw| {
        raw.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    });
    let models: Vec<Value> = engine
        .providers()
        .list_models(filter.as_deref())
        .iter()
        .map(to_wire_model)
        .collect();
    Ok(Json(LocationResponse::new(dir, models)))
}

/// `GET /api/model/default`
pub async fn model_default(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    raw_uri: axum::http::Uri,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let dir = resolve_location_directory(&state, raw_uri.query(), &headers);
    let default_wire = engine.providers().default_model().and_then(|default_ref| {
        engine
            .providers()
            .list_models(None)
            .into_iter()
            .find(|m| m.provider_id == default_ref.provider_id && m.id == default_ref.id)
            .map(|m| to_wire_model(&m))
    });
    Ok(Json(LocationResponse::new(dir, default_wire)))
}

/// `GET /api/agent`
pub async fn agent_list(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    raw_uri: axum::http::Uri,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let dir = resolve_location_directory(&state, raw_uri.query(), &headers);
    let agents: Vec<Value> = engine.agents().list().iter().map(to_wire_agent).collect();
    Ok(Json(LocationResponse::new(dir, agents)))
}

/// `GET /api/agent/{agent_id}`
pub async fn agent_get(
    State(state): State<PiguServerState>,
    Path(agent_id): Path<String>,
    headers: HeaderMap,
    raw_uri: axum::http::Uri,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let dir = resolve_location_directory(&state, raw_uri.query(), &headers);
    let agent = engine.agents().get(&agent_id).ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            ApiErrorBody::AgentNotFoundError {
                message: format!("Agent not found: {agent_id}"),
                agent_id,
            },
        )
    })?;
    Ok(Json(LocationResponse::new(dir, to_wire_agent(&agent))))
}

// ---------------------------------------------------------------------------
// 3. Sessions, Messages, Inbox, and Execution Control
// ---------------------------------------------------------------------------

/// Query params for `GET /api/session`.
#[derive(Debug, Default, Deserialize)]
pub struct SessionListQuery {
    /// Optional project filter.
    #[serde(default)]
    pub project: Option<String>,
    /// Optional multi-tenant / user isolation namespace filter.
    #[serde(default)]
    pub namespace: Option<String>,
    /// Optional exact workspace directory filter.
    #[serde(default)]
    pub directory: Option<String>,
    /// Optional parent session filter (`"null"` means roots only).
    #[serde(rename = "parentID", default)]
    pub parent_id: Option<String>,
    /// Roots-only flag.
    #[serde(default)]
    pub roots: Option<bool>,
    /// Substring title/directory filter.
    #[serde(default)]
    pub search: Option<String>,
    /// Include archived sessions.
    #[serde(default)]
    pub archived: Option<bool>,
    /// Sort order (`"asc"` or `"desc"`, default `"desc"`).
    #[serde(default)]
    pub order: Option<String>,
    /// Page size.
    #[serde(default)]
    pub limit: Option<usize>,
    /// Numeric offset cursor.
    #[serde(default)]
    pub cursor: Option<String>,
}

/// `GET /api/session`
pub async fn session_list(
    State(state): State<PiguServerState>,
    Query(query): Query<SessionListQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    state.maybe_trigger_background_external_sync();
    let offset = query
        .cursor
        .as_deref()
        .and_then(|c| c.parse::<usize>().ok())
        .unwrap_or(0);
    let limit = query.limit.unwrap_or(100).clamp(1, 5_000);
    let (parent_id, roots_only) = match query.parent_id.as_deref() {
        Some("null") => (None, true),
        Some(other) if !other.is_empty() => (Some(other.to_owned()), false),
        _ => (None, query.roots.unwrap_or(false)),
    };
    let ascending = query
        .order
        .as_deref()
        .is_some_and(|o| o.eq_ignore_ascii_case("asc"));

    let namespace = query
        .namespace
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| engine.default_namespace());

    let (items, has_more) = engine
        .list_sessions(&SessionListFilter {
            project_id: query.project,
            namespace,
            directory: query.directory,
            parent_id,
            roots_only,
            search: query.search,
            archived: query.archived,
            ascending,
            limit,
            offset,
        })
        .await?;

    let cursor = Some(ListCursor {
        previous: (offset > 0).then(|| offset.saturating_sub(limit).to_string()),
        next: has_more.then(|| offset.saturating_add(items.len()).to_string()),
    });

    Ok(Json(PaginatedResponse {
        data: items,
        cursor,
    }))
}

/// `POST /api/session`
pub async fn session_create(
    State(state): State<PiguServerState>,
    Json(input): Json<SessionCreateInput>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let info = engine.create_session(&input).await?;
    Ok(Json(json!({ "data": info })))
}

/// `GET /api/session/active`
pub async fn session_active(
    State(state): State<PiguServerState>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let active: BTreeMap<String, Value> = engine
        .active_sessions()
        .await
        .into_iter()
        .map(|sid| (sid, json!({ "type": "running" })))
        .collect();
    Ok(Json(json!({ "data": active })))
}

/// `GET /api/session/{session_id}`
pub async fn session_get(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let info = engine.get_session(&session_id).await?;
    Ok(Json(json!({ "data": info })))
}

/// `PATCH /api/session/{session_id}`
pub async fn session_update(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
    Json(patch): Json<SessionUpdateInput>,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    let _ = engine.update_session(&session_id, &patch).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/session/{session_id}`
pub async fn session_remove(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    engine.remove_session(&session_id).await?;
    if session_id.starts_with("ses_ext_") {
        pigu_pty::external::mark_external_session_deleted(&state.config().home_dir, &session_id);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Request body for `POST /api/session/{session_id}/view`.
#[derive(Debug, Deserialize)]
pub struct SessionViewInput {
    /// Observed idle timestamp (Unix ms).
    pub idle: i64,
}

/// `POST /api/session/{session_id}/view`
pub async fn session_view(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
    Json(body): Json<SessionViewInput>,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    engine.mark_viewed(&session_id, body.idle).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Request body for `POST /api/session/{session_id}/agent`.
#[derive(Debug, Deserialize)]
pub struct SwitchAgentInput {
    /// Target agent ID.
    pub agent: String,
}

/// `POST /api/session/{session_id}/agent`
pub async fn session_switch_agent(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
    Json(body): Json<SwitchAgentInput>,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    engine.switch_agent(&session_id, &body.agent).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Request body for `POST /api/session/{session_id}/model`.
#[derive(Debug, Deserialize)]
pub struct SwitchModelInput {
    /// Target model reference.
    pub model: ModelRef,
}

/// `POST /api/session/{session_id}/model`
pub async fn session_switch_model(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
    Json(body): Json<SwitchModelInput>,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    engine.switch_model(&session_id, &body.model).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/session/{session_id}/prompt`
pub async fn session_prompt(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
    Json(input): Json<SessionPromptInput>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let item = engine.prompt_item(&session_id, input).await?;
    Ok(Json(json!({ "data": item })))
}

/// `POST /api/session/{session_id}/synthetic`
pub async fn session_synthetic(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
    Json(input): Json<SessionSyntheticInput>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let item = engine.synthetic_item(&session_id, input).await?;
    Ok(Json(json!({ "data": item })))
}

/// `POST /api/session/{session_id}/compact`
pub async fn session_compact(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
    body: Option<Json<SessionCompactInput>>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let input = body.map(|b| b.0).unwrap_or_default();
    let item = engine.compact_item(&session_id, input).await?;
    Ok(Json(json!({ "data": item })))
}

/// Query params for `POST /api/session/{session_id}/interrupt`.
#[derive(Debug, Default, Deserialize)]
pub struct SessionInterruptQuery {
    /// When `true`, resume pending steering/control inbox items once interrupted.
    #[serde(default)]
    pub resume: Option<bool>,
}

/// `POST /api/session/{session_id}/interrupt`
pub async fn session_interrupt(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
    Query(query): Query<SessionInterruptQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let interrupted = engine
        .interrupt_with_resume(&session_id, query.resume.unwrap_or(false))
        .await?;
    Ok(Json(json!({ "interrupted": interrupted })))
}

/// `POST /api/location/reload`: cancels pending permissions/forms, reloads providers, and emits `location.shutdown`.
pub async fn location_reload(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    raw_uri: axum::http::Uri,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    let dir = resolve_location_directory(&state, raw_uri.query(), &headers);
    engine.permissions().cancel_all_pending().await;
    engine.forms().cancel_all_pending().await;
    state.reload_providers(Some(&dir));
    engine.bus().publish(
        event_types::LOCATION_SHUTDOWN,
        Some(&dir),
        json!({ "directory": dir }),
    );
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/session/{session_id}/background`: detaches caller wait while keeping session active.
pub async fn session_background(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    let _ = engine.get_session(&session_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Request body for `POST /api/session/{session_id}/generate` (transient one-shot reply / `/btw`).
#[derive(Debug, Deserialize)]
pub struct SessionGenerateInput {
    /// Prompt text to answer transiently without mutating session history.
    #[serde(alias = "text")]
    pub prompt: String,
    /// Optional additional system prompt.
    #[serde(default)]
    pub system: Option<String>,
    /// Optional model override.
    #[serde(default)]
    pub model: Option<ModelRef>,
}

/// `POST /api/session/{session_id}/generate`: transient one-shot generation against current session context.
pub async fn session_generate(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
    Json(input): Json<SessionGenerateInput>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let text = engine
        .generate_transient(
            &session_id,
            &input.prompt,
            input.system.as_deref(),
            input.model,
            tokio_util::sync::CancellationToken::new(),
        )
        .await?;
    Ok(Json(json!({ "data": { "text": text } })))
}

/// Request body for `POST /api/experimental/session/import`.
#[derive(Debug, Deserialize)]
pub struct SessionImportInput {
    /// Imported session metadata.
    pub info: pigu_schema::session::SessionInfo,
    /// Imported ordered message list.
    #[serde(default)]
    pub messages: Vec<pigu_schema::session::SessionMessage>,
    /// Optional target workspace override.
    #[serde(default)]
    pub location: Option<pigu_schema::api::LocationRef>,
}

/// `POST /api/experimental/session/import`: imports a session + messages into SQLite.
pub async fn session_import(
    State(state): State<PiguServerState>,
    Json(input): Json<SessionImportInput>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let dir_override = input.location.as_ref().map(|l| l.directory.as_str());
    let imported = engine
        .import_session(&input.info, &input.messages, dir_override)
        .await?;
    Ok(Json(json!({ "data": imported })))
}

/// `POST /api/session/{session_id}/wait`
pub async fn session_wait(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    engine.wait(&session_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/session/{session_id}/revert/stage`
pub async fn session_revert_stage(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
    Json(input): Json<SessionRevertStageInput>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let revert = engine.revert_stage(&session_id, input).await?;
    Ok(Json(json!({ "data": revert })))
}

/// `DELETE /api/session/{session_id}/revert`
pub async fn session_revert_clear(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    engine.revert_clear(&session_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/session/{session_id}/revert/commit`
pub async fn session_revert_commit(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    engine.revert_commit(&session_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/session/{session_id}/fork`
pub async fn session_fork(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
    body: Option<Json<SessionForkInput>>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let before = body.and_then(|b| b.0.before);
    let forked = engine.fork_session(&session_id, before.as_deref()).await?;
    Ok(Json(json!({ "data": forked })))
}

/// Request body for `POST /api/session/{session_id}/shell`.
#[derive(Debug, Deserialize)]
pub struct SessionShellInput {
    /// Optional message ID.
    #[serde(default)]
    pub id: Option<String>,
    /// Shell command string.
    pub command: String,
}

/// `POST /api/session/{session_id}/shell`
pub async fn session_shell(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
    Json(body): Json<SessionShellInput>,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    let _ = engine
        .run_direct_shell(&session_id, body.id, body.command)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/session/{session_id}/context`
pub async fn session_context(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    if session_id.starts_with("ses_ext_") {
        state.refresh_external_session_on_demand(&session_id).await;
    }
    let ctx = engine.load_context(&session_id).await?;
    Ok(Json(json!({ "data": ctx })))
}

/// `GET /api/session/{session_id}/inbox`
pub async fn session_inbox_list(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let items = engine.list_inbox(&session_id).await?;
    Ok(Json(json!({ "data": items })))
}

/// `DELETE /api/session/{session_id}/inbox/{inbox_id}`
pub async fn session_inbox_cancel(
    State(state): State<PiguServerState>,
    Path((session_id, inbox_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    engine.cancel_inbox(&session_id, &inbox_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `PATCH /api/session/{session_id}/inbox/{inbox_id}`
pub async fn session_inbox_update(
    State(state): State<PiguServerState>,
    Path((session_id, inbox_id)): Path<(String, String)>,
    Json(body): Json<SessionInboxUpdateInput>,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    engine
        .update_inbox_delivery(&session_id, &inbox_id, body.delivery)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Query params for `GET /api/session/{session_id}/message`.
#[derive(Debug, Default, Deserialize)]
pub struct MessageListQuery {
    /// Page size.
    #[serde(default)]
    pub limit: Option<usize>,
    /// Offset cursor.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Sort order (`"asc"` or `"desc"`).
    #[serde(default)]
    pub order: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MessagePageCursor {
    id: String,
    order: String,
    direction: String,
}

fn encode_message_cursor(id: &str, order: &str, direction: &str) -> String {
    use base64::Engine;
    let payload = json!({
        "id": id,
        "order": order,
        "direction": direction,
    });
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload.to_string().as_bytes())
}

fn decode_message_cursor(raw: &str) -> Option<MessagePageCursor> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(raw)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(raw))
        .ok()?;
    serde_json::from_slice::<MessagePageCursor>(&bytes).ok()
}

/// `GET /api/session/{session_id}/message`
pub async fn session_message_list(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
    Query(query): Query<MessageListQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    if session_id.starts_with("ses_ext_")
        && query.cursor.is_none()
        && !engine.is_active(&session_id).await
    {
        state.refresh_external_session_on_demand(&session_id).await;
    }
    let limit = query.limit.unwrap_or(50).clamp(1, 500);

    // Match `@opencode/server` `MessageHandler`:
    // 1. Default order is `"desc"` (newest messages first).
    // 2. Cursor is base64url JSON `{ id, order, direction }`, preserving `order` across `loadMore()` calls
    //    even when the client omits `order` on follow-up pages.
    let decoded_cursor = query.cursor.as_deref().and_then(decode_message_cursor);
    let numeric_offset = if decoded_cursor.is_none() {
        query
            .cursor
            .as_deref()
            .and_then(|c| c.parse::<usize>().ok())
            .unwrap_or(0)
    } else {
        0
    };

    let order_str = decoded_cursor
        .as_ref()
        .map(|c| c.order.as_str())
        .or(query.order.as_deref())
        .unwrap_or("desc");
    let descending = !order_str.eq_ignore_ascii_case("asc");
    let canonical_order = if descending { "desc" } else { "asc" };

    let (messages, has_more) = engine
        .list_messages_with_cursor(
            &session_id,
            limit,
            numeric_offset,
            descending,
            decoded_cursor.as_ref().map(|c| c.id.as_str()),
            decoded_cursor.as_ref().map(|c| c.direction.as_str()),
        )
        .await?;

    let first_id = messages
        .first()
        .map(pigu_schema::session::SessionMessage::id);
    let last_id = messages
        .last()
        .map(pigu_schema::session::SessionMessage::id);
    let is_previous_nav = decoded_cursor
        .as_ref()
        .is_some_and(|c| c.direction.eq_ignore_ascii_case("previous"));
    let has_previous = if is_previous_nav {
        has_more
    } else {
        decoded_cursor.is_some() || numeric_offset > 0
    };
    let has_next = if is_previous_nav {
        !messages.is_empty()
    } else {
        has_more
    };

    let cursor = Some(ListCursor {
        previous: has_previous
            .then_some(first_id)
            .flatten()
            .map(|id| encode_message_cursor(id, canonical_order, "previous")),
        next: has_next
            .then_some(last_id)
            .flatten()
            .map(|id| encode_message_cursor(id, canonical_order, "next")),
    });

    Ok(Json(PaginatedResponse {
        data: messages,
        cursor,
    }))
}

/// `GET /api/session/{session_id}/message/{message_id}`
pub async fn session_message_get(
    State(state): State<PiguServerState>,
    Path((session_id, message_id)): Path<(String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let msg = engine.get_message(&session_id, &message_id).await?;
    Ok(Json(json!({ "data": msg })))
}

// ---------------------------------------------------------------------------
// 4. Permissions & Forms
// ---------------------------------------------------------------------------

/// `GET /api/permission/request`
pub async fn permission_request_list(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    raw_uri: axum::http::Uri,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let dir = resolve_location_directory(&state, raw_uri.query(), &headers);
    let list = engine.permissions().list_all().await;
    Ok(Json(LocationResponse::new(dir, list)))
}

/// `GET /api/session/{session_id}/permission`
pub async fn session_permission_list(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let _ = engine.get_session(&session_id).await?;
    let list = engine.permissions().list_for_session(&session_id).await;
    Ok(Json(json!({ "data": list })))
}

/// `POST /api/session/{session_id}/permission`
pub async fn session_permission_create(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
    Json(input): Json<PermissionCreateInput>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let req = engine
        .permissions()
        .create_request(&session_id, input)
        .await?;
    Ok(Json(json!({
        "data": {
            "id": req.id,
            "effect": "ask",
            "sessionID": req.session_id,
            "action": req.action,
            "resources": req.resources,
            "save": req.save,
            "metadata": req.metadata,
        }
    })))
}

/// `GET /api/session/{session_id}/permission/{request_id}`
pub async fn session_permission_get(
    State(state): State<PiguServerState>,
    Path((session_id, request_id)): Path<(String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let req = engine
        .permissions()
        .get(&request_id)
        .await
        .filter(|r| r.session_id == session_id)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                ApiErrorBody::PermissionNotFoundError {
                    message: format!("Permission request not found: {request_id}"),
                    request_id,
                },
            )
        })?;
    Ok(Json(json!({ "data": req })))
}

/// `POST /api/session/{session_id}/permission/{request_id}/reply`
pub async fn session_permission_reply(
    State(state): State<PiguServerState>,
    Path((session_id, request_id)): Path<(String, String)>,
    Json(body): Json<PermissionReplyInput>,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    engine
        .permissions()
        .reply(&session_id, &request_id, body.decision, body.message)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Query params for `GET /api/permission/saved`.
#[derive(Debug, Default, Deserialize)]
pub struct SavedPermissionQuery {
    /// Target project ID.
    #[serde(rename = "projectID", default)]
    pub project_id: Option<String>,
}

fn to_wire_permission_saved(row: &pigu_schema::permission::PermissionSaved) -> Value {
    json!({
        "id": row.id,
        "projectID": row.project_id,
        "action": row.action,
        "resource": row.resource,
        "time": {
            "created": row.time_created,
            "updated": row.time_updated,
        },
        "timeCreated": row.time_created,
        "timeUpdated": row.time_updated,
    })
}

/// `GET /api/permission/saved`
pub async fn permission_saved_list(
    State(state): State<PiguServerState>,
    Query(query): Query<SavedPermissionQuery>,
    headers: HeaderMap,
    raw_uri: axum::http::Uri,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let db = engine
        .db()
        .ok_or_else(|| ApiError::unavailable("pigu-db", "SQLite store unavailable"))?;
    let project_id = if let Some(pid) = query.project_id {
        pid
    } else {
        let dir = resolve_location_directory(&state, raw_uri.query(), &headers);
        db.find_project_by_directory(&dir)?
            .map(|p| p.id)
            .unwrap_or_default()
    };
    let rows: Vec<Value> = db
        .list_saved_permissions(&project_id)?
        .iter()
        .map(to_wire_permission_saved)
        .collect();
    Ok(Json(json!({ "data": rows })))
}

/// `PATCH /api/permission/saved/{id}`
pub async fn permission_saved_update(
    State(state): State<PiguServerState>,
    Path(id): Path<String>,
    Json(body): Json<PermissionSavedUpdateInput>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let db = engine
        .db()
        .ok_or_else(|| ApiError::unavailable("pigu-db", "SQLite store unavailable"))?;
    let updated =
        db.update_saved_permission(&id, body.action.as_deref(), body.resource.as_deref())?;
    Ok(Json(json!({ "data": to_wire_permission_saved(&updated) })))
}

/// `DELETE /api/permission/saved/{id}`
pub async fn permission_saved_remove(
    State(state): State<PiguServerState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    let db = engine
        .db()
        .ok_or_else(|| ApiError::unavailable("pigu-db", "SQLite store unavailable"))?;
    let _ = db.remove_saved_permission(&id)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/form`
pub async fn form_list(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    raw_uri: axum::http::Uri,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let dir = resolve_location_directory(&state, raw_uri.query(), &headers);
    let forms = engine.forms().list_pending().await;
    Ok(Json(LocationResponse::new(dir, forms)))
}

fn to_wire_form_detail(info: &pigu_schema::form::FormInfo) -> Value {
    let state = match info.status {
        pigu_schema::form::FormStatus::Pending => json!({ "status": "pending" }),
        pigu_schema::form::FormStatus::Replied => json!({
            "status": "answered",
            "answer": info.answers.clone().unwrap_or_else(|| json!({})),
        }),
        pigu_schema::form::FormStatus::Cancelled => json!({ "status": "cancelled" }),
    };
    let mut val = serde_json::to_value(info).unwrap_or_else(|_| json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert("state".to_owned(), state);
    }
    val
}

/// `GET /api/session/{session_id}/form`
pub async fn session_form_list(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let _ = engine.get_session(&session_id).await?;
    let forms = engine.forms().list_pending_for_session(&session_id).await;
    Ok(Json(json!({ "data": forms })))
}

/// `POST /api/session/{session_id}/form`
pub async fn session_form_create(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
    Json(input): Json<FormCreateInput>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let info = engine.forms().create(&session_id, input).await?;
    Ok(Json(json!({ "data": info })))
}

/// `GET /api/session/{session_id}/form/{form_id}`
pub async fn session_form_get(
    State(state): State<PiguServerState>,
    Path((session_id, form_id)): Path<(String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let info = engine.forms().get(&session_id, &form_id).await?;
    Ok(Json(json!({ "data": to_wire_form_detail(&info) })))
}

/// `POST /api/session/{session_id}/form/{form_id}/reply`
pub async fn session_form_reply(
    State(state): State<PiguServerState>,
    Path((session_id, form_id)): Path<(String, String)>,
    Json(body): Json<FormReplyInput>,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    let _ = engine
        .forms()
        .reply(&session_id, &form_id, body.answers)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/session/{session_id}/form/{form_id}/cancel`
pub async fn session_form_cancel(
    State(state): State<PiguServerState>,
    Path((session_id, form_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    let _ = engine.forms().cancel(&session_id, &form_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// 5. MCP Server Management & Voice Transcription
// ---------------------------------------------------------------------------

/// `GET /api/mcp`
pub async fn mcp_list(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    raw_uri: axum::http::Uri,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let dir = resolve_location_directory(&state, raw_uri.query(), &headers);
    let servers = engine.mcp().list_servers().await;
    Ok(Json(LocationResponse::new(dir, servers)))
}

/// `PUT /api/mcp/{server}` and `PUT /api/experimental/mcp/{server}`
pub async fn mcp_add(
    State(state): State<PiguServerState>,
    Path(server): Path<String>,
    headers: HeaderMap,
    raw_uri: axum::http::Uri,
    Json(input): Json<McpAddInput>,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    let dir = resolve_location_directory(&state, raw_uri.query(), &headers);
    persist_mcp_config_change(&state, &server, Some(&input.config));
    engine
        .mcp()
        .add_server(server.clone(), input.config)
        .await?;
    emit_mcp_changed(engine, &dir, &server, "added");
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/mcp/{server}` and `DELETE /api/experimental/mcp/{server}`
pub async fn mcp_remove(
    State(state): State<PiguServerState>,
    Path(server): Path<String>,
    headers: HeaderMap,
    raw_uri: axum::http::Uri,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    let dir = resolve_location_directory(&state, raw_uri.query(), &headers);
    engine.mcp().remove_server(&server).await?;
    persist_mcp_config_change(&state, &server, None);
    emit_mcp_changed(engine, &dir, &server, "removed");
    Ok(StatusCode::NO_CONTENT)
}

fn persist_mcp_config_change(
    state: &PiguServerState,
    server: &str,
    config: Option<&pigu_schema::mcp::McpServerConfig>,
) {
    let cfg_dir = &state.config().config_dir;
    let cfg_path = cfg_dir.join("pigu.json");
    let mut doc = std::fs::read_to_string(&cfg_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&pigu_providers::strip_jsonc(&raw)).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    if let Some(root) = doc.as_object_mut() {
        match config {
            Some(cfg) => {
                if let Ok(val) = serde_json::to_value(cfg) {
                    let entry = root.entry("mcp".to_owned()).or_insert_with(|| json!({}));
                    if let Some(map) = entry.as_object_mut() {
                        map.insert(server.to_owned(), val);
                    }
                }
            }
            None => {
                for key in ["mcp", "mcpServers"] {
                    if let Some(map) = root.get_mut(key).and_then(Value::as_object_mut) {
                        map.remove(server);
                    }
                }
            }
        }
    }
    let _ = std::fs::create_dir_all(cfg_dir);
    if let Ok(serialized) = serde_json::to_string_pretty(&doc) {
        let _ = std::fs::write(&cfg_path, format!("{serialized}\n"));
    }
}

/// `POST /api/mcp/{server}/connect` and `POST /api/experimental/mcp/{server}/connect`
pub async fn mcp_connect(
    State(state): State<PiguServerState>,
    Path(server): Path<String>,
    headers: HeaderMap,
    raw_uri: axum::http::Uri,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    let dir = resolve_location_directory(&state, raw_uri.query(), &headers);
    engine.mcp().connect(&server).await?;
    emit_mcp_changed(engine, &dir, &server, "connected");
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/mcp/{server}/disconnect` and `POST /api/experimental/mcp/{server}/disconnect`
pub async fn mcp_disconnect(
    State(state): State<PiguServerState>,
    Path(server): Path<String>,
    headers: HeaderMap,
    raw_uri: axum::http::Uri,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    let dir = resolve_location_directory(&state, raw_uri.query(), &headers);
    engine.mcp().disconnect(&server).await?;
    emit_mcp_changed(engine, &dir, &server, "disconnected");
    Ok(StatusCode::NO_CONTENT)
}

fn emit_mcp_changed(engine: &SessionEngine, dir: &str, server: &str, action: &str) {
    let payload = json!({ "server": server, "name": server, "action": action });
    engine
        .bus()
        .publish(event_types::MCP_STATUS_CHANGED, Some(dir), payload.clone());
    engine.bus().publish(
        event_types::MCP_RESOURCES_CHANGED,
        Some(dir),
        payload.clone(),
    );
    engine
        .bus()
        .publish(event_types::MCP_UPDATED, Some(dir), payload);
}

/// `GET /api/mcp/resource`
pub async fn mcp_resource_catalog(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    raw_uri: axum::http::Uri,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let dir = resolve_location_directory(&state, raw_uri.query(), &headers);
    let entries = engine.mcp().resource_catalog().await;
    let template_entries = engine.mcp().resource_template_catalog().await;
    let resources: Vec<Value> = entries
        .into_iter()
        .map(|entry| {
            let mut obj = json!({
                "server": entry.server,
                "name": entry.resource.name,
                "uri": entry.resource.uri,
            });
            if let Some(map) = obj.as_object_mut() {
                if let Some(desc) = entry.resource.description {
                    map.insert("description".to_owned(), Value::String(desc));
                }
                if let Some(mime) = entry.resource.mime_type {
                    map.insert("mimeType".to_owned(), Value::String(mime));
                }
            }
            obj
        })
        .collect();
    let templates: Vec<Value> = template_entries
        .into_iter()
        .map(|entry| {
            let mut obj = json!({
                "server": entry.server,
                "name": entry.template.name,
                "uriTemplate": entry.template.uri_template,
            });
            if let Some(map) = obj.as_object_mut() {
                if let Some(desc) = entry.template.description {
                    map.insert("description".to_owned(), Value::String(desc));
                }
                if let Some(mime) = entry.template.mime_type {
                    map.insert("mimeType".to_owned(), Value::String(mime));
                }
            }
            obj
        })
        .collect();
    Ok(Json(LocationResponse::new(
        dir,
        json!({
            "resources": resources,
            "templates": templates,
        }),
    )))
}

/// `GET /api/experimental/voice/models`
pub async fn voice_models(
    State(state): State<PiguServerState>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let raw = engine.providers().voice_models();
    let default_model = raw.first().map(|m| m.id.clone());
    let models: Vec<Value> = raw
        .into_iter()
        .map(|m| {
            json!({
                "id": m.id,
                "model": m.id,
                "provider": m.provider_id,
                "providerID": m.provider_id,
                "name": m.name,
                "transports": ["websocket"],
                "available": true,
            })
        })
        .collect();
    let mut data = json!({ "models": models });
    if let (Some(def), Some(obj)) = (default_model, data.as_object_mut()) {
        obj.insert("default".to_owned(), Value::String(def));
    }
    Ok(Json(json!({ "data": data })))
}

/// `POST /api/experimental/voice/session`
pub async fn voice_session(
    State(state): State<PiguServerState>,
    Json(input): Json<VoiceSessionInput>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let endpoint = engine
        .providers()
        .resolve_voice_endpoint(input.provider_id.as_deref())
        .ok_or_else(|| {
            ApiError::unavailable(
                "voice",
                "No OpenAI-compatible provider configured for voice transcription",
            )
        })?;
    let transport = VoiceTransportInfo {
        mode: "http-transcribe".to_owned(),
        url: "/api/experimental/voice/transcribe".to_owned(),
        provider_id: endpoint.provider_id,
        model_id: input.model_id.unwrap_or_else(|| "whisper-1".to_owned()),
    };
    Ok(Json(json!({ "data": { "transport": transport } })))
}

/// Query params for `POST /api/experimental/voice/transcribe`.
#[derive(Debug, Default, Deserialize)]
pub struct VoiceTranscribeQuery {
    /// Optional provider ID override.
    #[serde(rename = "providerID", default)]
    pub provider_id: Option<String>,
    /// Optional transcription model ID (`whisper-1` default).
    #[serde(rename = "modelID", default)]
    pub model_id: Option<String>,
    /// Optional language hint.
    #[serde(default)]
    pub language: Option<String>,
}

/// `POST /api/experimental/voice/transcribe`: transcribes raw uploaded audio bytes.
pub async fn voice_transcribe(
    State(state): State<PiguServerState>,
    Query(query): Query<VoiceTranscribeQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    if body.is_empty() {
        return Err(ApiError::invalid_request("empty audio payload", None));
    }
    let endpoint = engine
        .providers()
        .resolve_voice_endpoint(query.provider_id.as_deref())
        .ok_or_else(|| {
            ApiError::unavailable(
                "voice",
                "No OpenAI-compatible provider configured for voice transcription",
            )
        })?;
    let mime = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("audio/webm");
    let model = query.model_id.as_deref().unwrap_or("whisper-1");
    let result = transcribe_audio(
        engine.providers().http_client(),
        TranscribeRequest {
            base_url: &endpoint.base_url,
            api_key: &endpoint.api_key,
            model_id: model,
            filename: "recording.webm",
            mime_type: mime,
            audio_bytes: body.to_vec(),
            language: query.language.as_deref(),
        },
    )
    .await
    .map_err(|e| ApiError::unavailable("voice", e.to_string()))?;

    Ok(Json(json!({ "data": result })))
}
