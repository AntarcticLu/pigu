//! Cross-language SDK extension HTTP handlers: dynamic custom agents, callback tool
//! registration/reply, and self-describing `OpenAPI` 3.1.0 specification (`GET /api/openapi.json`).

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use pigu_core::SessionEngine;
use pigu_schema::api::LocationResponse;
use pigu_schema::event::event_types;
use pigu_schema::provider::AgentInfo;
use pigu_schema::sdk::{AgentUpsertInput, SdkProviderConfigInput, SdkToolCallReply, SdkToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};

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

fn wire_agent(a: &AgentInfo) -> Value {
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

fn header_directory(state: &PiguServerState, headers: &HeaderMap) -> String {
    if let Some(hdr) = headers
        .get("x-pigu-directory")
        .or_else(|| headers.get("x-opencode-directory"))
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return pigu_pty::fs::strip_windows_verbatim_str(hdr);
    }
    pigu_pty::fs::strip_windows_verbatim_str(
        &state.config().default_directory.display().to_string(),
    )
}

/// `POST /api/agent`: Dynamically registers or updates a custom (non-native) agent.
pub async fn agent_register(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    Json(input): Json<AgentUpsertInput>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let info = engine.register_agent(input)?;
    let dir = header_directory(&state, &headers);
    Ok(Json(LocationResponse::new(dir, wire_agent(&info))))
}

/// `DELETE /api/agent/{agent_id}`: Removes a dynamically registered custom agent.
pub async fn agent_remove(
    State(state): State<PiguServerState>,
    Path(agent_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    engine.remove_agent(&agent_id)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/sdk/tool`: Lists all currently registered cross-language SDK callback tools.
pub async fn sdk_tool_list(
    State(state): State<PiguServerState>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    Ok(Json(json!({ "data": engine.sdk_tools().list() })))
}

/// `POST /api/sdk/tool`: Registers or updates a cross-language SDK callback tool.
pub async fn sdk_tool_register(
    State(state): State<PiguServerState>,
    Json(spec): Json<SdkToolSpec>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let registered = engine.sdk_tools().register(spec)?;
    Ok(Json(json!({ "data": registered })))
}

/// Query params for `DELETE /api/sdk/tool`.
#[derive(Debug, Default, Deserialize)]
pub struct SdkToolOwnerQuery {
    /// Owner identifier whose tools should all be unregistered.
    #[serde(rename = "ownerID", default)]
    pub owner_id: Option<String>,
}

/// `DELETE /api/sdk/tool?ownerID=...`: Unregisters all SDK callback tools owned by `ownerID`.
pub async fn sdk_tool_unregister_owner(
    State(state): State<PiguServerState>,
    Query(query): Query<SdkToolOwnerQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let owner_id = query
        .owner_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ApiError::invalid_request("missing query parameter `ownerID`", Some("ownerID"))
        })?;
    let removed = engine.sdk_tools().unregister_owner(owner_id).await;
    Ok(Json(json!({ "data": { "removed": removed } })))
}

/// `DELETE /api/sdk/tool/{name}`: Unregisters one SDK callback tool by name.
pub async fn sdk_tool_unregister(
    State(state): State<PiguServerState>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    engine.sdk_tools().unregister(&name).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Query params for `GET /api/sdk/tool/call`.
#[derive(Debug, Default, Deserialize)]
pub struct SdkToolCallListQuery {
    /// Optional owner ID filter.
    #[serde(rename = "ownerID", default)]
    pub owner_id: Option<String>,
    /// Optional session ID filter.
    #[serde(rename = "sessionID", default)]
    pub session_id: Option<String>,
}

/// `GET /api/sdk/tool/call`: Lists pending SDK callback tool invocations awaiting a reply.
pub async fn sdk_tool_call_list(
    State(state): State<PiguServerState>,
    Query(query): Query<SdkToolCallListQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let pending = engine
        .sdk_tools()
        .list_pending_calls(query.owner_id.as_deref(), query.session_id.as_deref())
        .await;
    Ok(Json(json!({ "data": pending })))
}

/// `POST /api/sdk/tool/call/{call_id}/reply`: Delivers output or error for an in-flight SDK tool call.
pub async fn sdk_tool_call_reply(
    State(state): State<PiguServerState>,
    Path(call_id): Path<String>,
    Json(reply): Json<SdkToolCallReply>,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    engine.sdk_tools().reply(&call_id, reply).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/sdk/provider`: Programmatically registers or updates a cloud LLM provider at runtime
/// (optionally persisting into `<config_dir>/pigu.json` when `persist: true`).
pub async fn sdk_provider_configure(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    Json(input): Json<SdkProviderConfigInput>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = require_engine(&state)?;
    let cfg_dir = state.config().config_dir.clone();
    let info = engine
        .providers()
        .configure_cloud_provider(&input, &cfg_dir)
        .map_err(|err| ApiError::invalid_request(err.to_string(), None))?;

    if input.persist {
        persist_sdk_provider_to_config(&cfg_dir, &input, info.base_url.as_deref())?;
    }

    let dir = header_directory(&state, &headers);
    engine.bus().publish(
        event_types::CREDENTIAL_UPDATED,
        Some(&dir),
        json!({ "providerID": info.id }),
    );
    Ok(Json(json!({ "data": info })))
}

/// `DELETE /api/sdk/provider/{provider_id}`: Removes a programmatically configured provider from memory.
pub async fn sdk_provider_remove(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    Path(provider_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let engine = require_engine(&state)?;
    if !engine.providers().remove_provider(&provider_id) {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            pigu_schema::api::ApiErrorBody::ProviderNotFoundError {
                message: format!("Provider not found: {provider_id}"),
                provider_id,
            },
        ));
    }
    let dir = header_directory(&state, &headers);
    engine.bus().publish(
        event_types::CREDENTIAL_UPDATED,
        Some(&dir),
        json!({ "providerID": provider_id }),
    );
    Ok(StatusCode::NO_CONTENT)
}

fn persist_sdk_provider_to_config(
    cfg_dir: &std::path::Path,
    input: &SdkProviderConfigInput,
    resolved_base_url: Option<&str>,
) -> Result<(), ApiError> {
    let cfg_path = cfg_dir.join("pigu.json");
    let mut doc = std::fs::read_to_string(&cfg_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));

    let Some(root) = doc.as_object_mut() else {
        return Ok(());
    };
    let providers = root
        .entry("provider")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if !providers.is_object() {
        *providers = Value::Object(serde_json::Map::new());
    }
    if let Some(prov_map) = providers.as_object_mut() {
        let mut entry = serde_json::Map::new();
        if let Some(name) = input.name.as_deref().filter(|s| !s.trim().is_empty()) {
            entry.insert("name".to_owned(), Value::String(name.trim().to_owned()));
        }
        let mut opts = serde_json::Map::new();
        opts.insert("apiKey".to_owned(), Value::String(input.api_key.clone()));
        if let Some(url) = resolved_base_url.filter(|s| !s.trim().is_empty()) {
            opts.insert("baseURL".to_owned(), Value::String(url.to_owned()));
        }
        if let Some(proxy) = input.proxy.as_deref().filter(|s| !s.trim().is_empty()) {
            opts.insert("proxy".to_owned(), Value::String(proxy.trim().to_owned()));
        }
        entry.insert("options".to_owned(), Value::Object(opts));
        if !input.models.is_empty() {
            let mut models_obj = serde_json::Map::new();
            for m in &input.models {
                let mid = m.trim();
                if !mid.is_empty() {
                    models_obj.insert(mid.to_owned(), json!({ "name": mid }));
                }
            }
            entry.insert("models".to_owned(), Value::Object(models_obj));
        }
        prov_map.insert(input.id.trim().to_owned(), Value::Object(entry));
    }

    std::fs::create_dir_all(cfg_dir)
        .map_err(|err| ApiError::unavailable("pigu-config", err.to_string()))?;
    let serialized = serde_json::to_string_pretty(&doc)
        .map_err(|err| ApiError::unavailable("pigu-config", err.to_string()))?;
    std::fs::write(&cfg_path, format!("{serialized}\n"))
        .map_err(|err| ApiError::unavailable("pigu-config", err.to_string()))?;
    Ok(())
}

/// `GET /api/openapi.json`: Self-describing `OpenAPI` 3.1.0 specification generated directly by `pigu-server`.
pub async fn openapi_spec(State(state): State<PiguServerState>) -> impl IntoResponse {
    let version = env!("CARGO_PKG_VERSION");
    let servers: Vec<Value> = state
        .config()
        .advertised_urls
        .iter()
        .map(|url| json!({ "url": url }))
        .collect();
    Json(build_openapi_document(version, servers))
}

/// Constructs the canonical `OpenAPI` 3.1.0 specification document for Pigu's HTTP/SSE/SDK surface.
#[must_use]
pub fn build_openapi_document(version: &str, servers: Vec<Value>) -> Value {
    let resolved_servers = if servers.is_empty() {
        vec![json!({ "url": "http://127.0.0.1:4096" })]
    } else {
        servers
    };
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "Pigu Agent Engine API",
            "version": version,
            "description": "Pure-Rust multi-engine AI workspace kernel supporting cloud providers, 9 native CLI engines, custom agents, cross-language callback tools, real-time SSE streaming, MCP, PTY, Git/Worktree, memory, and multi-agent Swarm/SubAgent orchestration."
        },
        "servers": resolved_servers,
        "security": [{ "basicAuth": [] }],
        "paths": Value::Object(build_openapi_paths()),
        "components": {
            "securitySchemes": {
                "basicAuth": {
                    "type": "http",
                    "scheme": "basic",
                    "description": "Optional HTTP Basic Auth (`pigu:<password>`). Required when server is launched with `--password` or `pigu service`."
                }
            },
            "schemas": Value::Object(build_openapi_schemas())
        }
    })
}

fn build_openapi_paths() -> serde_json::Map<String, Value> {
    let mut paths = serde_json::Map::new();
    let entries: [(&str, Value); 34] = [
        (
            "/global/health",
            json!({
                "get": {
                    "operationId": "health",
                    "summary": "Server health probe (unauthenticated)",
                    "security": [],
                    "responses": { "200": { "description": "Healthy server status" } }
                }
            }),
        ),
        (
            "/api/info",
            json!({
                "get": {
                    "operationId": "server.info",
                    "summary": "Server version and advertised URLs",
                    "responses": { "200": { "description": "Server metadata" } }
                }
            }),
        ),
        (
            "/api/openapi.json",
            json!({
                "get": {
                    "operationId": "openapi.spec",
                    "summary": "OpenAPI 3.1.0 schema for Pigu HTTP/SSE/SDK endpoints",
                    "responses": { "200": { "description": "OpenAPI 3.1.0 JSON document" } }
                }
            }),
        ),
        (
            "/api/event",
            json!({
                "get": {
                    "operationId": "event.subscribe",
                    "summary": "Real-time Server-Sent Events stream (text deltas, tool calls, sdk.tool.requested, permission.asked, swarm/subagent updates)",
                    "parameters": [{
                        "name": "types",
                        "in": "query",
                        "required": false,
                        "schema": { "type": "string" },
                        "description": "Comma-separated event type filter"
                    }],
                    "responses": { "200": { "description": "text/event-stream of ServerEvent JSON frames" } }
                }
            }),
        ),
        (
            "/api/provider",
            json!({
                "get": {
                    "operationId": "provider.list",
                    "summary": "List configured cloud providers and detected local native CLI engines",
                    "responses": { "200": { "description": "Provider catalog" } }
                }
            }),
        ),
        (
            "/api/provider/{providerID}",
            json!({
                "get": {
                    "operationId": "provider.get",
                    "summary": "Get one provider by ID",
                    "parameters": [{ "name": "providerID", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": { "200": { "description": "Provider detail" } }
                }
            }),
        ),
        (
            "/api/sdk/provider",
            json!({
                "post": {
                    "operationId": "sdk.provider.configure",
                    "summary": "Programmatically register or update a cloud provider (apiKey, baseUrl, protocol, proxy, models)",
                    "requestBody": {
                        "required": true,
                        "content": { "application/json": { "schema": { "$ref": "#/components/schemas/SdkProviderConfigInput" } } }
                    },
                    "responses": { "200": { "description": "Configured ProviderInfo" } }
                }
            }),
        ),
        (
            "/api/sdk/provider/{providerID}",
            json!({
                "delete": {
                    "operationId": "sdk.provider.remove",
                    "summary": "Remove a runtime-configured cloud provider by ID",
                    "parameters": [{ "name": "providerID", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": { "204": { "description": "Removed" } }
                }
            }),
        ),
        (
            "/api/model",
            json!({
                "get": {
                    "operationId": "model.list",
                    "summary": "List available models across all configured providers",
                    "responses": { "200": { "description": "Model list" } }
                }
            }),
        ),
        (
            "/api/model/default",
            json!({
                "get": {
                    "operationId": "model.default",
                    "summary": "Resolve the active default model",
                    "responses": { "200": { "description": "Default model or null" } }
                }
            }),
        ),
        (
            "/api/agent",
            json!({
                "get": {
                    "operationId": "agent.list",
                    "summary": "List built-in and dynamically registered custom agents",
                    "responses": { "200": { "description": "Agent catalog" } }
                },
                "post": {
                    "operationId": "agent.register",
                    "summary": "Dynamically register or update a custom SDK agent",
                    "requestBody": {
                        "required": true,
                        "content": { "application/json": { "schema": { "$ref": "#/components/schemas/AgentUpsertInput" } } }
                    },
                    "responses": { "200": { "description": "Registered agent" } }
                }
            }),
        ),
        (
            "/api/agent/{agentID}",
            json!({
                "get": {
                    "operationId": "agent.get",
                    "summary": "Get one agent by ID",
                    "parameters": [{ "name": "agentID", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": { "200": { "description": "Agent detail" } }
                },
                "delete": {
                    "operationId": "agent.remove",
                    "summary": "Delete a dynamically registered custom agent",
                    "parameters": [{ "name": "agentID", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": { "204": { "description": "Deleted" } }
                }
            }),
        ),
        (
            "/api/sdk/tool",
            json!({
                "get": {
                    "operationId": "sdk.tool.list",
                    "summary": "List registered cross-language SDK callback tools",
                    "responses": { "200": { "description": "Tool list" } }
                },
                "post": {
                    "operationId": "sdk.tool.register",
                    "summary": "Register or update an external cross-language callback tool",
                    "requestBody": {
                        "required": true,
                        "content": { "application/json": { "schema": { "$ref": "#/components/schemas/SdkToolSpec" } } }
                    },
                    "responses": { "200": { "description": "Registered tool" } }
                },
                "delete": {
                    "operationId": "sdk.tool.unregisterOwner",
                    "summary": "Unregister all SDK callback tools owned by ownerID",
                    "parameters": [{ "name": "ownerID", "in": "query", "required": true, "schema": { "type": "string" } }],
                    "responses": { "200": { "description": "Removed tool names" } }
                }
            }),
        ),
        (
            "/api/sdk/tool/{name}",
            json!({
                "delete": {
                    "operationId": "sdk.tool.unregister",
                    "summary": "Unregister one SDK callback tool by name",
                    "parameters": [{ "name": "name", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": { "204": { "description": "Unregistered" } }
                }
            }),
        ),
        (
            "/api/sdk/tool/call",
            json!({
                "get": {
                    "operationId": "sdk.tool.call.list",
                    "summary": "List pending SDK callback tool invocations awaiting reply",
                    "parameters": [
                        { "name": "ownerID", "in": "query", "required": false, "schema": { "type": "string" } },
                        { "name": "sessionID", "in": "query", "required": false, "schema": { "type": "string" } }
                    ],
                    "responses": { "200": { "description": "Pending call list" } }
                }
            }),
        ),
        (
            "/api/sdk/tool/call/{callID}/reply",
            json!({
                "post": {
                    "operationId": "sdk.tool.call.reply",
                    "summary": "Submit result or error for a pending SDK callback tool invocation",
                    "parameters": [{ "name": "callID", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "requestBody": {
                        "required": true,
                        "content": { "application/json": { "schema": { "$ref": "#/components/schemas/SdkToolCallReply" } } }
                    },
                    "responses": { "204": { "description": "Accepted" } }
                }
            }),
        ),
        (
            "/api/session",
            json!({
                "get": {
                    "operationId": "session.list",
                    "summary": "List sessions with pagination and filters",
                    "responses": { "200": { "description": "Paginated SessionInfo list" } }
                },
                "post": {
                    "operationId": "session.create",
                    "summary": "Create a new session or adopt an existing session ID",
                    "requestBody": {
                        "required": true,
                        "content": { "application/json": { "schema": { "$ref": "#/components/schemas/SessionCreateInput" } } }
                    },
                    "responses": { "200": { "description": "Created SessionInfo" } }
                }
            }),
        ),
        (
            "/api/session/{sessionID}",
            json!({
                "get": {
                    "operationId": "session.get",
                    "summary": "Get one session by ID",
                    "parameters": [{ "name": "sessionID", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": { "200": { "description": "SessionInfo" } }
                },
                "patch": {
                    "operationId": "session.update",
                    "summary": "Update session title, metadata, permissions, or archive state",
                    "parameters": [{ "name": "sessionID", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": { "204": { "description": "Updated" } }
                },
                "delete": {
                    "operationId": "session.remove",
                    "summary": "Delete a session",
                    "parameters": [{ "name": "sessionID", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": { "204": { "description": "Deleted" } }
                }
            }),
        ),
        (
            "/api/session/{sessionID}/prompt",
            json!({
                "post": {
                    "operationId": "session.prompt",
                    "summary": "Admit a user prompt and schedule agent execution",
                    "parameters": [{ "name": "sessionID", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "requestBody": {
                        "required": true,
                        "content": { "application/json": { "schema": { "$ref": "#/components/schemas/SessionPromptInput" } } }
                    },
                    "responses": { "200": { "description": "Admitted inbox item ID" } }
                }
            }),
        ),
        (
            "/api/session/{sessionID}/wait",
            json!({
                "post": {
                    "operationId": "session.wait",
                    "summary": "Wait for the current session execution drain to settle",
                    "parameters": [{ "name": "sessionID", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": { "204": { "description": "Session is idle" } }
                }
            }),
        ),
        (
            "/api/session/{sessionID}/interrupt",
            json!({
                "post": {
                    "operationId": "session.interrupt",
                    "summary": "Interrupt an active session drain",
                    "parameters": [{ "name": "sessionID", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": { "204": { "description": "Interrupted" } }
                }
            }),
        ),
        (
            "/api/session/{sessionID}/compact",
            json!({
                "post": {
                    "operationId": "session.compact",
                    "summary": "Trigger context compaction (delegating to native CLI compaction when supported)",
                    "parameters": [{ "name": "sessionID", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": { "200": { "description": "Compaction admitted" } }
                }
            }),
        ),
        (
            "/api/session/{sessionID}/message",
            json!({
                "get": {
                    "operationId": "session.messages",
                    "summary": "List messages in a session timeline",
                    "parameters": [{ "name": "sessionID", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": { "200": { "description": "Paginated SessionMessage list" } }
                }
            }),
        ),
        (
            "/api/session/{sessionID}/agent",
            json!({
                "post": {
                    "operationId": "session.switchAgent",
                    "summary": "Switch active agent for a session",
                    "parameters": [{ "name": "sessionID", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": { "204": { "description": "Switched" } }
                }
            }),
        ),
        (
            "/api/session/{sessionID}/model",
            json!({
                "post": {
                    "operationId": "session.switchModel",
                    "summary": "Switch active model for a session",
                    "parameters": [{ "name": "sessionID", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": { "204": { "description": "Switched" } }
                }
            }),
        ),
        (
            "/api/session/{sessionID}/diff",
            json!({
                "get": {
                    "operationId": "session.diff",
                    "summary": "Inspect workspace file diffs touched by a session",
                    "parameters": [{ "name": "sessionID", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": { "200": { "description": "File diffs" } }
                }
            }),
        ),
        (
            "/api/session/{sessionID}/command",
            json!({
                "post": {
                    "operationId": "session.command",
                    "summary": "Invoke a slash command (native CLI or Pigu built-in)",
                    "parameters": [{ "name": "sessionID", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": { "204": { "description": "Dispatched" } }
                }
            }),
        ),
        (
            "/api/session/{sessionID}/permission/{requestID}/reply",
            json!({
                "post": {
                    "operationId": "permission.reply",
                    "summary": "Reply once/always/reject to a pending permission request",
                    "parameters": [
                        { "name": "sessionID", "in": "path", "required": true, "schema": { "type": "string" } },
                        { "name": "requestID", "in": "path", "required": true, "schema": { "type": "string" } }
                    ],
                    "responses": { "204": { "description": "Replied" } }
                }
            }),
        ),
        (
            "/api/session/{sessionID}/form/{formID}/reply",
            json!({
                "post": {
                    "operationId": "form.reply",
                    "summary": "Submit answers for an interactive form",
                    "parameters": [
                        { "name": "sessionID", "in": "path", "required": true, "schema": { "type": "string" } },
                        { "name": "formID", "in": "path", "required": true, "schema": { "type": "string" } }
                    ],
                    "responses": { "204": { "description": "Replied" } }
                }
            }),
        ),
        (
            "/api/mcp",
            json!({
                "get": {
                    "operationId": "mcp.list",
                    "summary": "List configured MCP servers and connection states",
                    "responses": { "200": { "description": "MCP status map" } }
                }
            }),
        ),
        (
            "/api/skill",
            json!({
                "get": {
                    "operationId": "skill.list",
                    "summary": "List discovered skills for the target workspace",
                    "responses": { "200": { "description": "Skill list" } }
                }
            }),
        ),
        (
            "/api/rpc/pigu.memory/{method}",
            json!({
                "post": {
                    "operationId": "memory.rpc",
                    "summary": "Invoke Pigu persistent memory RPC methods",
                    "parameters": [{ "name": "method", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": { "200": { "description": "RPC result" } }
                }
            }),
        ),
        (
            "/api/rpc/pigu.swarm/{method}",
            json!({
                "post": {
                    "operationId": "swarm.rpc",
                    "summary": "Invoke multi-agent Swarm orchestration RPC methods",
                    "parameters": [{ "name": "method", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": { "200": { "description": "RPC result" } }
                }
            }),
        ),
        (
            "/api/rpc/pigu.subagent/{method}",
            json!({
                "post": {
                    "operationId": "subagent.rpc",
                    "summary": "Invoke SubAgent management RPC methods",
                    "parameters": [{ "name": "method", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": { "200": { "description": "RPC result" } }
                }
            }),
        ),
    ];
    for (k, v) in entries {
        paths.insert(k.to_owned(), v);
    }
    paths
}

fn build_openapi_schemas() -> serde_json::Map<String, Value> {
    let mut schemas = serde_json::Map::new();
    let entries: [(&str, Value); 11] = [
        (
            "AgentUpsertInput",
            json!({
                "type": "object",
                "required": ["id", "name"],
                "properties": {
                    "id": { "type": "string" },
                    "name": { "type": "string" },
                    "description": { "type": "string" },
                    "mode": { "type": "string", "enum": ["primary", "subagent", "all"] },
                    "hidden": { "type": "boolean" },
                    "prompt": { "type": "string" },
                    "steps": { "type": "integer", "minimum": 1 },
                    "temperature": { "type": "number" },
                    "model": { "$ref": "#/components/schemas/ModelRef" },
                    "permissions": { "type": "array", "items": { "$ref": "#/components/schemas/PermissionRule" } }
                }
            }),
        ),
        (
            "ModelRef",
            json!({
                "type": "object",
                "required": ["providerID", "id"],
                "properties": {
                    "providerID": { "type": "string" },
                    "id": { "type": "string" },
                    "variant": { "type": "string" }
                }
            }),
        ),
        (
            "PermissionRule",
            json!({
                "type": "object",
                "required": ["action", "pattern", "decision"],
                "properties": {
                    "action": { "type": "string" },
                    "pattern": { "type": "string" },
                    "decision": { "type": "string", "enum": ["allow", "deny", "ask"] }
                }
            }),
        ),
        (
            "SdkToolSpec",
            json!({
                "type": "object",
                "required": ["name", "description"],
                "properties": {
                    "name": { "type": "string" },
                    "description": { "type": "string" },
                    "parameters": { "type": "object" },
                    "sessionID": { "type": "string" },
                    "ownerID": { "type": "string" },
                    "timeoutMs": { "type": "integer", "minimum": 1_000, "maximum": 600_000 }
                }
            }),
        ),
        (
            "SdkToolCallRequest",
            json!({
                "type": "object",
                "required": ["callID", "sessionID", "name", "input", "created"],
                "properties": {
                    "callID": { "type": "string" },
                    "sessionID": { "type": "string" },
                    "name": { "type": "string" },
                    "input": {},
                    "ownerID": { "type": "string" },
                    "created": { "type": "integer" }
                }
            }),
        ),
        (
            "SdkToolCallReply",
            json!({
                "type": "object",
                "properties": {
                    "output": {},
                    "content": { "type": "array", "items": { "type": "object" } },
                    "metadata": { "type": "object" },
                    "error": { "type": "string" }
                }
            }),
        ),
        (
            "SessionCreateInput",
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "parentID": { "type": "string" },
                    "namespace": { "type": "string" },
                    "toolProfile": { "type": "string", "enum": ["full", "chat", "none"] },
                    "allowedTools": { "type": "array", "items": { "type": "string" } },
                    "disabledTools": { "type": "array", "items": { "type": "string" } },
                    "responseFormat": { "$ref": "#/components/schemas/ResponseFormat" },
                    "location": {
                        "type": "object",
                        "required": ["directory"],
                        "properties": { "directory": { "type": "string" } }
                    },
                    "title": { "type": "string" },
                    "agent": { "type": "string" },
                    "model": { "$ref": "#/components/schemas/ModelRef" },
                    "system": { "type": "string" },
                    "metadata": { "type": "object" },
                    "permissions": { "type": "array", "items": { "$ref": "#/components/schemas/PermissionRule" } }
                }
            }),
        ),
        (
            "SessionPromptInput",
            json!({
                "type": "object",
                "required": ["text"],
                "properties": {
                    "id": { "type": "string" },
                    "text": { "type": "string" },
                    "files": { "type": "array", "items": { "type": "object" } },
                    "skills": { "type": "array", "items": { "type": "object" } },
                    "reasoningEffort": { "type": "string" },
                    "responseFormat": { "$ref": "#/components/schemas/ResponseFormat" },
                    "delivery": { "type": "string", "enum": ["steer", "queue"] },
                    "resume": { "type": "boolean" },
                    "metadata": { "type": "object" }
                }
            }),
        ),
        (
            "ResponseFormat",
            json!({
                "type": "object",
                "required": ["type"],
                "properties": {
                    "type": { "type": "string", "enum": ["text", "json_object", "json_schema"] },
                    "name": { "type": "string" },
                    "description": { "type": "string" },
                    "schema": { "type": "object" },
                    "strict": { "type": "boolean" }
                }
            }),
        ),
        (
            "SdkProviderConfigInput",
            json!({
                "type": "object",
                "required": ["id", "apiKey"],
                "properties": {
                    "id": { "type": "string" },
                    "name": { "type": "string" },
                    "protocol": { "type": "string", "enum": ["openai-chat", "openai-responses", "anthropic", "gemini"] },
                    "apiKey": { "type": "string" },
                    "baseUrl": { "type": "string" },
                    "proxy": { "type": "string" },
                    "models": { "type": "array", "items": { "type": "string" } },
                    "defaultModel": { "type": "string" },
                    "persist": { "type": "boolean" }
                }
            }),
        ),
        (
            "ServerEvent",
            json!({
                "type": "object",
                "required": ["id", "type", "data"],
                "properties": {
                    "id": { "type": "string" },
                    "type": { "type": "string" },
                    "created": { "type": "integer" },
                    "location": { "type": "object" },
                    "metadata": { "type": "object" },
                    "data": {}
                }
            }),
        ),
    ];
    for (k, v) in entries {
        schemas.insert(k.to_owned(), v);
    }
    schemas
}
