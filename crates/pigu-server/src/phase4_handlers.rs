//! Phase 4 desktop frontend compatibility handlers: Config, Shells, Commands, Plugins,
//! Integrations, Credentials, Usage Limits, References, Session Diff/Command/Skill/Move, Media, and Pairing.

use std::collections::BTreeMap;
use std::sync::{LazyLock, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::IntoResponse;
use pigu_pty::git::{DiffOptions, vcs_diff};
use pigu_schema::api::{ApiErrorBody, LocationResponse, RpcCallInput, RpcCallOutput};
use pigu_schema::event::event_types;
use pigu_schema::session::{InboxDelivery, SessionPromptInput};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::error::ApiError;
use crate::state::PiguServerState;

type HandlerResult<T> = Result<T, ApiError>;

fn resolve_dir(state: &PiguServerState, uri: &Uri, headers: &HeaderMap) -> String {
    if let Some(q) = uri.query() {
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
                    return decoded;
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
        return hdr.trim().to_owned();
    }
    state.config().default_directory.display().to_string()
}

// ============================================================================
// 1. Config & Shells (`GET /api/config`, `GET /api/config/shell`, `PATCH /api/experimental/config`)
// ============================================================================

/// `GET /api/config`: returns loaded Pigu configuration documents.
pub async fn config_get(State(state): State<PiguServerState>) -> HandlerResult<impl IntoResponse> {
    let cfg_path = state.config().config_dir.join("pigu.json");
    let legacy_path = state
        .config()
        .home_dir
        .join(".config")
        .join("opencode")
        .join("opencode.json");

    let mut entries = Vec::new();
    for path in [&legacy_path, &cfg_path] {
        if let Ok(raw) = std::fs::read_to_string(path)
            && let Ok(info) = serde_json::from_str::<Value>(&raw)
            && info.is_object()
        {
            entries.push(json!({
                "type": "document",
                "path": path.display().to_string(),
                "info": info,
            }));
        }
    }
    Ok(Json(entries))
}

/// `GET /api/config/shell`: lists available OS shells for terminal & agent execution.
pub async fn config_shells() -> HandlerResult<impl IntoResponse> {
    let mut shells = Vec::new();
    #[cfg(windows)]
    {
        for (name, path) in [
            ("PowerShell", "pwsh.exe"),
            ("Windows PowerShell", "powershell.exe"),
            ("Command Prompt", "cmd.exe"),
        ] {
            shells.push(json!({ "path": path, "name": name, "acceptable": true }));
        }
    }
    #[cfg(not(windows))]
    {
        for (name, path) in [
            ("zsh", "/bin/zsh"),
            ("bash", "/bin/bash"),
            ("sh", "/bin/sh"),
            ("fish", "/opt/homebrew/bin/fish"),
        ] {
            if std::path::Path::new(path).exists() {
                shells.push(json!({ "path": path, "name": name, "acceptable": true }));
            }
        }
    }
    Ok(Json(shells))
}

/// `PATCH /api/experimental/config`: patches the primary Pigu user configuration file (`pigu.json`).
pub async fn config_update(
    State(state): State<PiguServerState>,
    Json(patch): Json<Value>,
) -> HandlerResult<StatusCode> {
    let cfg_dir = state.config().config_dir.clone();
    let cfg_path = cfg_dir.join("pigu.json");
    let mut doc = std::fs::read_to_string(&cfg_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));

    if let (Some(target), Some(updates)) = (doc.as_object_mut(), patch.as_object()) {
        for (k, v) in updates {
            if v.is_null() {
                target.remove(k);
            } else {
                target.insert(k.clone(), v.clone());
            }
        }
    }

    std::fs::create_dir_all(&cfg_dir)
        .map_err(|e| ApiError::unavailable("pigu-config", e.to_string()))?;
    let serialized = serde_json::to_string_pretty(&doc)
        .map_err(|e| ApiError::unavailable("pigu-config", e.to_string()))?;
    std::fs::write(&cfg_path, serialized)
        .map_err(|e| ApiError::unavailable("pigu-config", e.to_string()))?;

    if let Some(engine) = state.engine() {
        engine
            .bus()
            .publish(event_types::CONFIG_UPDATED, None, json!({}));
    }
    Ok(StatusCode::NO_CONTENT)
}

// ============================================================================
// 2. Commands, Plugins, Usage Limits, References, Shells, Media, Pairing
// ============================================================================

/// `GET /api/command`: built-in Pigu slash command catalog.
pub async fn command_list(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    uri: Uri,
) -> HandlerResult<impl IntoResponse> {
    let dir = resolve_dir(&state, &uri, &headers);
    let cmds = vec![
        json!({ "name": "compact", "description": "Compact conversation history to save context window" }),
        json!({ "name": "review", "description": "Review uncommitted Git changes in the current workspace" }),
        json!({ "name": "help", "description": "Show Pigu usage tips and keyboard shortcuts" }),
    ];
    Ok(Json(LocationResponse::new(dir, cmds)))
}

fn builtin_plugins() -> Vec<Value> {
    // Advertise Pigu's native Rust RPC plugins (plus transitional opencode.* IDs for the current UI).
    let ids = [
        "pigu.memory",
        "pigu.swarm",
        "pigu.subagent",
        "pigu.mobile",
        "pigu.goal",
        "pigu.sandbox",
        "opencode.memory",
        "opencode.swarm",
        "opencode.subagent",
        "opencode.goal",
        "opencode.sandbox",
    ];
    ids.into_iter()
        .map(|id| {
            json!({
                "id": id,
                "source": { "type": "builtin" },
                "features": { "server": true, "rpc": true },
                "state": { "status": "active" },
            })
        })
        .collect()
}

fn discover_external_plugins(state: &PiguServerState) -> Vec<Value> {
    let mut roots = Vec::new();
    if let Some(override_dir) = std::env::var_os("PIGU_PLUGINS_DIR")
        && !override_dir.is_empty()
    {
        roots.push(std::path::PathBuf::from(override_dir));
    }
    roots.push(state.config().config_dir.join("plugins"));
    roots.push(
        state
            .config()
            .home_dir
            .join(".config")
            .join("opencode")
            .join("plugins"),
    );

    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for root in roots {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        let mut dirs: Vec<std::path::PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs {
            let Some(manifest_path) = ["plugin.json", "manifest.json"]
                .into_iter()
                .map(|name| dir.join(name))
                .find(|p| p.is_file())
            else {
                continue;
            };
            let Ok(raw) = std::fs::read_to_string(&manifest_path) else {
                continue;
            };
            let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            let id = parsed
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    dir.file_name()
                        .and_then(|n| n.to_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                });
            let Some(id) = id else {
                continue;
            };
            if !seen.insert(id.clone()) {
                continue;
            }
            let has_mcp = parsed.get("mcp").is_some_and(|v| !v.is_null());
            out.push(json!({
                "id": id,
                "source": { "type": "local", "path": dir.display().to_string() },
                "features": { "gui": true, "server": has_mcp },
                "state": { "status": "active" },
            }));
        }
    }
    out
}

/// `GET /api/plugin`: active native Rust plugins plus discovered local external GUI plugins.
pub async fn plugin_list(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    uri: Uri,
) -> HandlerResult<impl IntoResponse> {
    let dir = resolve_dir(&state, &uri, &headers);
    let mut plugins = builtin_plugins();
    plugins.extend(discover_external_plugins(&state));
    Ok(Json(LocationResponse::new(dir, plugins)))
}

/// `POST /api/plugin/check`: returns active plugin status snapshot.
pub async fn plugin_check(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    uri: Uri,
) -> HandlerResult<impl IntoResponse> {
    let dir = resolve_dir(&state, &uri, &headers);
    let mut plugins = builtin_plugins();
    plugins.extend(discover_external_plugins(&state));
    Ok(Json(LocationResponse::new(dir, plugins)))
}

/// `GET /api/experimental/usage/limits`: returns `null` (pure local/BYOK Pigu mode).
pub async fn usage_limits(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    uri: Uri,
) -> HandlerResult<impl IntoResponse> {
    let dir = resolve_dir(&state, &uri, &headers);
    Ok(Json(LocationResponse::new(dir, Value::Null)))
}

/// `GET /api/reference`: returns empty external reference catalog.
pub async fn reference_list(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    uri: Uri,
) -> HandlerResult<impl IntoResponse> {
    let dir = resolve_dir(&state, &uri, &headers);
    Ok(Json(LocationResponse::new(dir, Vec::<Value>::new())))
}

/// `GET /api/shell`: returns empty background shell list.
pub async fn shell_list(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    uri: Uri,
) -> HandlerResult<impl IntoResponse> {
    let dir = resolve_dir(&state, &uri, &headers);
    Ok(Json(LocationResponse::new(dir, Vec::<Value>::new())))
}

/// `GET /api/experimental/media/{hash}`: returns 404 when blob is not present.
pub async fn media_get(AxumPath(hash): AxumPath<String>) -> HandlerResult<StatusCode> {
    Err(ApiError::new(
        StatusCode::NOT_FOUND,
        ApiErrorBody::FileNotFoundError {
            message: format!("Media blob not found: {hash}"),
            path: hash,
        },
    ))
}

/// `POST /api/pair`: returns loopback server pairing code payload.
pub async fn server_pair(State(state): State<PiguServerState>) -> HandlerResult<impl IntoResponse> {
    let url = state
        .config()
        .advertised_urls
        .first()
        .cloned()
        .unwrap_or_else(|| "http://127.0.0.1:4096".to_owned());
    let code = Uuid::new_v4().simple().to_string();
    Ok(Json(json!({
        "code": code,
        "url": url,
    })))
}

/// `GET /api/experimental/migration/v1`: reports that session history is already on V2 (`completed`).
pub async fn migration_v1_status() -> HandlerResult<impl IntoResponse> {
    Ok(Json(json!({ "status": "completed" })))
}

/// `POST /api/rpc/{pigu,opencode}.goal/{method}`: handles `/goal` GUI plugin status queries cleanly.
pub async fn goal_rpc(
    AxumPath(method): AxumPath<String>,
    Json(_payload): Json<RpcCallInput>,
) -> HandlerResult<Json<RpcCallOutput>> {
    match method.as_str() {
        "get" => Ok(Json(RpcCallOutput {
            output: Some(Value::Null),
        })),
        other => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            ApiErrorBody::RpcError {
                kind: "rpc.method_not_found".into(),
                message: format!("Unknown goal RPC method: {other}"),
                data: None,
            },
        )),
    }
}

static SANDBOX_STORE: LazyLock<RwLock<BTreeMap<String, Vec<Value>>>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));

/// `POST /api/rpc/{pigu,opencode}.sandbox/{method}`: handles live HTML/JSX/TSX/SVG Sandbox items.
pub async fn sandbox_rpc(
    AxumPath(method): AxumPath<String>,
    Json(payload): Json<RpcCallInput>,
) -> HandlerResult<Json<RpcCallOutput>> {
    let input = payload.input.unwrap_or_else(|| json!({}));
    let session_id = input
        .get("sessionID")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();

    match method.as_str() {
        "list" => {
            let items = SANDBOX_STORE
                .read()
                .ok()
                .and_then(|g| g.get(&session_id).cloned())
                .unwrap_or_default();
            Ok(Json(RpcCallOutput {
                output: Some(Value::Array(items)),
            }))
        }
        "get" => {
            let id = input.get("id").and_then(Value::as_str).unwrap_or_default();
            let found = SANDBOX_STORE
                .read()
                .ok()
                .and_then(|g| {
                    g.get(&session_id).and_then(|list| {
                        list.iter()
                            .find(|item| item.get("id").and_then(Value::as_str) == Some(id))
                            .cloned()
                    })
                })
                .unwrap_or(Value::Null);
            Ok(Json(RpcCallOutput {
                output: Some(found),
            }))
        }
        "upsert" => {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis());
            let now_i64 = i64::try_from(now).unwrap_or(i64::MAX);
            let id = input
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map_or_else(|| format!("sbx_{}", Uuid::new_v4().simple()), str::to_owned);
            let mut item = json!({
                "id": id,
                "sessionID": session_id,
                "title": input.get("title").and_then(Value::as_str).unwrap_or("Sandbox"),
                "language": input.get("language").and_then(Value::as_str).unwrap_or("html"),
                "code": input.get("code").and_then(Value::as_str).unwrap_or_default(),
                "createdAt": now_i64,
                "updatedAt": now_i64,
            });
            if let Some(obj) = item.as_object_mut() {
                for key in ["files", "entry", "hash"] {
                    if let Some(v) = input.get(key) {
                        obj.insert(key.to_owned(), v.clone());
                    }
                }
            }
            if let Ok(mut guard) = SANDBOX_STORE.write() {
                let list = guard.entry(session_id).or_default();
                if let Some(existing) = list
                    .iter_mut()
                    .find(|x| x.get("id").and_then(Value::as_str) == Some(id.as_str()))
                {
                    *existing = item.clone();
                } else {
                    list.push(item.clone());
                }
            }
            Ok(Json(RpcCallOutput { output: Some(item) }))
        }
        "remove" => {
            let id = input.get("id").and_then(Value::as_str).unwrap_or_default();
            let removed = SANDBOX_STORE.write().is_ok_and(|mut guard| {
                if let Some(list) = guard.get_mut(&session_id) {
                    let before = list.len();
                    list.retain(|x| x.get("id").and_then(Value::as_str) != Some(id));
                    list.len() != before
                } else {
                    false
                }
            });
            Ok(Json(RpcCallOutput {
                output: Some(Value::Bool(removed)),
            }))
        }
        other => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            ApiErrorBody::RpcError {
                kind: "rpc.method_not_found".into(),
                message: format!("Unknown sandbox RPC method: {other}"),
                data: None,
            },
        )),
    }
}

// ============================================================================
// 3. Integrations & Credentials (backed by `pigu.db`)
// ============================================================================

fn build_integrations(state: &PiguServerState) -> Vec<Value> {
    let stored = state
        .db()
        .and_then(|db| db.list_credentials().ok())
        .unwrap_or_default();

    let mut items = Vec::new();
    let mut seen = std::collections::BTreeSet::new();

    if let Some(engine) = state.engine() {
        for p in engine.providers().list_providers() {
            seen.insert(p.id.clone());
            let mut conns = Vec::new();
            for (cred, _active) in &stored {
                if cred.integration_id.as_deref() == Some(p.id.as_str()) {
                    conns.push(json!({
                        "type": "credential",
                        "id": cred.id,
                        "label": cred.label,
                        "method": "key",
                    }));
                }
            }
            for env_name in &p.env {
                if std::env::var(env_name).is_ok_and(|v| !v.trim().is_empty()) {
                    conns.push(json!({
                        "type": "env",
                        "name": env_name,
                    }));
                }
            }
            let methods = if p.source == "native-cli" {
                vec![json!({ "type": "env", "names": p.env })]
            } else {
                vec![json!({ "type": "key", "label": "API Key" })]
            };
            items.push(json!({
                "id": p.id,
                "name": p.name,
                "methods": methods,
                "connections": conns,
            }));
        }
    }

    for (id, name) in [
        ("pigutoken", "PiguToken"),
        ("openai", "OpenAI"),
        ("anthropic", "Anthropic"),
        ("google", "Google Gemini"),
        ("deepseek", "DeepSeek"),
        ("openrouter", "OpenRouter"),
    ] {
        if seen.insert(id.to_owned()) {
            let conns: Vec<Value> = stored
                .iter()
                .filter(|(c, _)| c.integration_id.as_deref() == Some(id))
                .map(|(c, _)| {
                    json!({
                        "type": "credential",
                        "id": c.id,
                        "label": c.label,
                        "method": "key",
                    })
                })
                .collect();
            items.push(json!({
                "id": id,
                "name": name,
                "methods": [{ "type": "key", "label": "API Key" }],
                "connections": conns,
            }));
        }
    }

    items
}

/// `GET /api/integration`
pub async fn integration_list(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    uri: Uri,
) -> HandlerResult<impl IntoResponse> {
    let dir = resolve_dir(&state, &uri, &headers);
    Ok(Json(LocationResponse::new(dir, build_integrations(&state))))
}

/// `GET /api/integration/{integration_id}`
pub async fn integration_get(
    State(state): State<PiguServerState>,
    AxumPath(integration_id): AxumPath<String>,
    headers: HeaderMap,
    uri: Uri,
) -> HandlerResult<impl IntoResponse> {
    let dir = resolve_dir(&state, &uri, &headers);
    let found = build_integrations(&state)
        .into_iter()
        .find(|item| item.get("id").and_then(Value::as_str) == Some(integration_id.as_str()))
        .unwrap_or_else(|| {
            json!({
                "id": integration_id,
                "name": integration_id,
                "methods": [{ "type": "key", "label": "API Key" }],
                "connections": [],
            })
        });
    Ok(Json(LocationResponse::new(dir, found)))
}

/// Request body for `POST /api/integration/{id}/connect/key`.
#[derive(Debug, Deserialize)]
pub struct ConnectKeyPayload {
    /// API key secret.
    pub key: String,
    /// Optional human-readable credential label.
    #[serde(default)]
    pub label: Option<String>,
}

/// `POST /api/integration/{integration_id}/connect/key`
pub async fn integration_connect_key(
    State(state): State<PiguServerState>,
    AxumPath(integration_id): AxumPath<String>,
    Json(payload): Json<ConnectKeyPayload>,
) -> HandlerResult<StatusCode> {
    let db = state
        .db()
        .ok_or_else(|| ApiError::unavailable("pigu-db", "Database not available"))?;
    let key = payload.key.trim();
    if key.is_empty() {
        return Err(ApiError::invalid_request(
            "API key is required",
            Some("key"),
        ));
    }
    let cred_id = format!("cred_{}", Uuid::new_v4().simple());
    let label = payload
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&integration_id);
    let stored_val = json!({ "type": "key", "key": key }).to_string();
    db.set_credential(&cred_id, label, &stored_val, Some(&integration_id))?;
    db.activate_credential(&cred_id)?;

    if let Some(engine) = state.engine() {
        engine
            .bus()
            .publish(event_types::INTEGRATION_UPDATED, None, json!({}));
        engine
            .bus()
            .publish(event_types::CREDENTIAL_UPDATED, None, json!({}));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/credential`
pub async fn credential_list(
    State(state): State<PiguServerState>,
) -> HandlerResult<impl IntoResponse> {
    let db = state
        .db()
        .ok_or_else(|| ApiError::unavailable("pigu-db", "Database not available"))?;
    let entries: Vec<Value> = db
        .list_credentials()?
        .into_iter()
        .map(|(c, active)| {
            let value = serde_json::from_str::<Value>(&c.value)
                .unwrap_or_else(|_| json!({ "type": "key", "key": c.value }));
            json!({
                "id": c.id,
                "integrationID": c.integration_id.unwrap_or_default(),
                "label": c.label,
                "active": active,
                "value": value,
            })
        })
        .collect();
    Ok(Json(json!({ "data": entries })))
}

/// Request body for `POST /api/credential`.
#[derive(Debug, Deserialize)]
pub struct CredentialCreatePayload {
    /// Optional ID override.
    #[serde(default)]
    pub id: Option<String>,
    /// Target integration ID.
    #[serde(rename = "integrationID")]
    pub integration_id: String,
    /// Optional label.
    #[serde(default)]
    pub label: Option<String>,
    /// Credential JSON payload.
    pub value: Value,
    /// Whether to activate immediately.
    #[serde(default)]
    pub activate: Option<bool>,
}

/// `POST /api/credential`
pub async fn credential_create(
    State(state): State<PiguServerState>,
    Json(payload): Json<CredentialCreatePayload>,
) -> HandlerResult<impl IntoResponse> {
    let db = state
        .db()
        .ok_or_else(|| ApiError::unavailable("pigu-db", "Database not available"))?;
    let id = payload
        .id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("cred_{}", Uuid::new_v4().simple()));
    let label = payload
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&payload.integration_id)
        .to_owned();
    db.set_credential(
        &id,
        &label,
        &payload.value.to_string(),
        Some(&payload.integration_id),
    )?;
    if payload.activate.unwrap_or(true) {
        db.activate_credential(&id)?;
    }
    if let Some(engine) = state.engine() {
        engine
            .bus()
            .publish(event_types::CREDENTIAL_UPDATED, None, json!({}));
    }
    Ok(Json(json!({
        "data": {
            "id": id,
            "integrationID": payload.integration_id,
            "label": label,
            "active": payload.activate.unwrap_or(true),
            "value": payload.value,
        }
    })))
}

/// Request body for `PATCH /api/credential/{id}`.
#[derive(Debug, Deserialize)]
pub struct CredentialUpdatePayload {
    /// Updated display label.
    pub label: String,
}

/// `PATCH /api/credential/{credential_id}`
pub async fn credential_update(
    State(state): State<PiguServerState>,
    AxumPath(credential_id): AxumPath<String>,
    Json(payload): Json<CredentialUpdatePayload>,
) -> HandlerResult<StatusCode> {
    let db = state
        .db()
        .ok_or_else(|| ApiError::unavailable("pigu-db", "Database not available"))?;
    db.update_credential_label(&credential_id, payload.label.trim())?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/credential/{credential_id}/activate`
pub async fn credential_activate(
    State(state): State<PiguServerState>,
    AxumPath(credential_id): AxumPath<String>,
) -> HandlerResult<StatusCode> {
    let db = state
        .db()
        .ok_or_else(|| ApiError::unavailable("pigu-db", "Database not available"))?;
    db.activate_credential(&credential_id)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/credential/{credential_id}`
pub async fn credential_remove(
    State(state): State<PiguServerState>,
    AxumPath(credential_id): AxumPath<String>,
) -> HandlerResult<StatusCode> {
    let db = state
        .db()
        .ok_or_else(|| ApiError::unavailable("pigu-db", "Database not available"))?;
    db.delete_credential(&credential_id)?;
    if let Some(engine) = state.engine() {
        engine
            .bus()
            .publish(event_types::CREDENTIAL_UPDATED, None, json!({}));
    }
    Ok(StatusCode::NO_CONTENT)
}

// ============================================================================
// 4. Session Diff, Command, Skill, and Move
// ============================================================================

/// `GET /api/session/{session_id}/diff`: computes Git file diffs for the session's workspace.
pub async fn session_diff(
    State(state): State<PiguServerState>,
    AxumPath(session_id): AxumPath<String>,
) -> HandlerResult<impl IntoResponse> {
    let engine = state
        .engine()
        .ok_or_else(|| ApiError::unavailable("pigu-core", "SessionEngine unavailable"))?;
    let session = engine.get_session(&session_id)?;
    let dir = std::path::PathBuf::from(session.location.directory);
    let diffs = tokio::task::spawn_blocking(move || {
        vcs_diff(
            &dir,
            pigu_schema::vcs::VcsMode::Working,
            &DiffOptions::default(),
        )
        .unwrap_or_default()
    })
    .await
    .unwrap_or_default();
    Ok(Json(json!({ "data": diffs })))
}

/// Request body for `POST /api/session/{session_id}/command`.
#[derive(Debug, Deserialize)]
pub struct SessionCommandPayload {
    /// Slash command name (without leading `/`).
    pub command: String,
    /// Optional command arguments string.
    #[serde(default)]
    pub arguments: Option<String>,
}

/// `POST /api/session/{session_id}/command`: executes a slash command on the session.
pub async fn session_command(
    State(state): State<PiguServerState>,
    AxumPath(session_id): AxumPath<String>,
    Json(payload): Json<SessionCommandPayload>,
) -> HandlerResult<impl IntoResponse> {
    let engine = state
        .engine()
        .ok_or_else(|| ApiError::unavailable("pigu-core", "SessionEngine unavailable"))?;
    let cmd = payload.command.trim().trim_start_matches('/');
    let args = payload.arguments.as_deref().unwrap_or_default().trim();
    if cmd.eq_ignore_ascii_case("compact") {
        let id = engine
            .compact(
                &session_id,
                pigu_schema::session::SessionCompactInput::default(),
            )
            .await?;
        return Ok(Json(json!({ "data": { "id": id } })));
    }
    let text = if args.is_empty() {
        format!("/{cmd}")
    } else {
        format!("/{cmd} {args}")
    };
    let id = engine
        .prompt(
            &session_id,
            SessionPromptInput {
                text,
                delivery: InboxDelivery::Steer,
                resume: true,
                ..SessionPromptInput::default()
            },
        )
        .await?;
    Ok(Json(json!({ "data": { "id": id } })))
}

/// Request body for `POST /api/experimental/session/{session_id}/skill`.
#[derive(Debug, Deserialize)]
pub struct SessionSkillPayload {
    /// Skill name / ID.
    pub name: String,
    /// Optional user prompt accompanying the skill.
    #[serde(default)]
    pub arguments: Option<String>,
}

/// `POST /api/experimental/session/{session_id}/skill`: invokes a skill inside the session.
pub async fn session_skill(
    State(state): State<PiguServerState>,
    AxumPath(session_id): AxumPath<String>,
    Json(payload): Json<SessionSkillPayload>,
) -> HandlerResult<impl IntoResponse> {
    let engine = state
        .engine()
        .ok_or_else(|| ApiError::unavailable("pigu-core", "SessionEngine unavailable"))?;
    let prompt_text = match payload.arguments.as_deref().map(str::trim) {
        Some(args) if !args.is_empty() => format!("Use skill `{}`: {args}", payload.name.trim()),
        _ => format!("Use skill `{}`.", payload.name.trim()),
    };
    let id = engine
        .prompt(
            &session_id,
            SessionPromptInput {
                text: prompt_text,
                delivery: InboxDelivery::Steer,
                resume: true,
                ..SessionPromptInput::default()
            },
        )
        .await?;
    Ok(Json(json!({ "data": { "id": id } })))
}

/// Request body for `POST /api/session/{session_id}/move`.
#[derive(Debug, Deserialize)]
pub struct SessionMovePayload {
    /// Target location containing `directory`.
    pub location: pigu_schema::api::LocationRef,
}

/// `POST /api/session/{session_id}/move`: moves the session to a new directory.
pub async fn session_move(
    State(state): State<PiguServerState>,
    AxumPath(session_id): AxumPath<String>,
    Json(payload): Json<SessionMovePayload>,
) -> HandlerResult<StatusCode> {
    let db = state
        .db()
        .ok_or_else(|| ApiError::unavailable("pigu-db", "Database not available"))?;
    let target = payload.location.directory.trim();
    if target.is_empty() {
        return Err(ApiError::invalid_request(
            "location.directory is required",
            Some("location.directory"),
        ));
    }
    let _ = db.move_session_directory(&session_id, target)?;
    Ok(StatusCode::NO_CONTENT)
}

// ============================================================================
// 5. Unified Account & Space Identity (`GET /api/actor`, `PUT /api/actor`)
// ============================================================================

const ACTOR_KV_KEY: &str = "pigu:active_actor";

/// Sanitized active user and space identity returned by `GET /api/actor`.
///
/// Secrets and OAuth/API tokens are never stored in or returned by this structure.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ActiveActor {
    /// Stable actor ID (`"local"` in offline local mode).
    pub id: String,
    /// Human-readable display name.
    pub display_name: String,
    /// Optional email or handle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// Optional avatar URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    /// Active provider identifier (`"local"` or external plugin `AuthProvider` ID).
    pub provider_id: String,
    /// Human-readable provider display name.
    pub provider_name: String,
    /// Active workspace / tenant space ID.
    pub workspace_id: String,
    /// Human-readable active space name.
    pub workspace_name: String,
    /// Role labels in the active space.
    #[serde(default)]
    pub roles: Vec<String>,
    /// Whether signed in to an external provider.
    pub authenticated: bool,
    /// `"local"` or `"cloud"`.
    pub mode: String,
}

impl Default for ActiveActor {
    fn default() -> Self {
        Self {
            id: "local".to_owned(),
            display_name: "Local User".to_owned(),
            email: None,
            avatar_url: None,
            provider_id: "local".to_owned(),
            provider_name: "Local Space".to_owned(),
            workspace_id: "local".to_owned(),
            workspace_name: "Local Space (Offline)".to_owned(),
            roles: vec!["owner".to_owned()],
            authenticated: false,
            mode: "local".to_owned(),
        }
    }
}

/// Request payload for `PUT /api/actor`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateActorPayload {
    /// Optional actor ID override.
    pub id: Option<String>,
    /// Optional display name.
    pub display_name: Option<String>,
    /// Optional email (pass empty string to clear).
    pub email: Option<String>,
    /// Optional avatar URL (pass empty string to clear).
    pub avatar_url: Option<String>,
    /// Optional provider ID.
    pub provider_id: Option<String>,
    /// Optional provider display name.
    pub provider_name: Option<String>,
    /// Optional active space ID.
    pub workspace_id: Option<String>,
    /// Optional active space display name.
    pub workspace_name: Option<String>,
    /// Optional role labels.
    pub roles: Option<Vec<String>>,
    /// Optional authenticated flag.
    pub authenticated: Option<bool>,
    /// Optional operating mode (`"local"` or `"cloud"`).
    pub mode: Option<String>,
}

fn load_active_actor(state: &PiguServerState) -> ActiveActor {
    state
        .db()
        .and_then(|db| db.kv_get(ACTOR_KV_KEY).ok().flatten())
        .and_then(|raw| serde_json::from_str::<ActiveActor>(&raw).ok())
        .unwrap_or_default()
}

fn non_empty_or(value: &str, fallback: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn sanitize_actor(actor: ActiveActor) -> ActiveActor {
    let provider_id = non_empty_or(&actor.provider_id, "local");
    let provider_fallback = if provider_id == "local" {
        "Local Space"
    } else {
        provider_id.as_str()
    };
    let roles = if actor.roles.is_empty() {
        vec!["owner".to_owned()]
    } else {
        actor.roles
    };
    ActiveActor {
        id: non_empty_or(&actor.id, "local"),
        display_name: non_empty_or(&actor.display_name, "Local User"),
        email: actor
            .email
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
        avatar_url: actor
            .avatar_url
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
        provider_name: non_empty_or(&actor.provider_name, provider_fallback),
        provider_id,
        workspace_id: non_empty_or(&actor.workspace_id, "local"),
        workspace_name: non_empty_or(&actor.workspace_name, "Local Space (Offline)"),
        roles,
        authenticated: actor.authenticated,
        mode: if actor.mode.eq_ignore_ascii_case("cloud") {
            "cloud".to_owned()
        } else {
            "local".to_owned()
        },
    }
}

/// `GET /api/actor`: returns the sanitized current actor and active space identity.
pub async fn actor_get(State(state): State<PiguServerState>) -> HandlerResult<impl IntoResponse> {
    Ok(Json(sanitize_actor(load_active_actor(&state))))
}

/// `PUT /api/actor`: updates the persisted sanitized actor and active space metadata.
pub async fn actor_update(
    State(state): State<PiguServerState>,
    Json(payload): Json<UpdateActorPayload>,
) -> HandlerResult<impl IntoResponse> {
    let db = state
        .db()
        .ok_or_else(|| ApiError::unavailable("pigu-db", "Database not available"))?;

    let mut actor = load_active_actor(&state);
    if let Some(id) = payload.id {
        actor.id = id;
    }
    if let Some(display_name) = payload.display_name {
        actor.display_name = display_name;
    }
    if let Some(email) = payload.email {
        actor.email = if email.trim().is_empty() {
            None
        } else {
            Some(email)
        };
    }
    if let Some(avatar_url) = payload.avatar_url {
        actor.avatar_url = if avatar_url.trim().is_empty() {
            None
        } else {
            Some(avatar_url)
        };
    }
    if let Some(provider_id) = payload.provider_id {
        actor.provider_id = provider_id;
    }
    if let Some(provider_name) = payload.provider_name {
        actor.provider_name = provider_name;
    }
    if let Some(workspace_id) = payload.workspace_id {
        actor.workspace_id = workspace_id;
    }
    if let Some(workspace_name) = payload.workspace_name {
        actor.workspace_name = workspace_name;
    }
    if let Some(roles) = payload.roles {
        actor.roles = roles;
    }
    if let Some(authenticated) = payload.authenticated {
        actor.authenticated = authenticated;
    }
    if let Some(mode) = payload.mode {
        actor.mode = mode;
    }

    let sanitized = sanitize_actor(actor);
    let encoded = serde_json::to_string(&sanitized)
        .map_err(|e| ApiError::unavailable("pigu-actor", e.to_string()))?;
    db.kv_set(ACTOR_KV_KEY, &encoded)?;

    Ok(Json(sanitized))
}
