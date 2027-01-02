//! Phase 4 desktop frontend compatibility handlers: Config, Shells, Commands, Plugins,
//! Integrations, Credentials, Usage Limits, References, Session Diff/Command/Skill/Move, Media, and Pairing.

use std::collections::BTreeMap;
use std::sync::{LazyLock, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::IntoResponse;
use pigu_providers::multimodal::{
    detect_model_modality, detect_model_protocol, normalize_base_url, parse_protocol_str,
    protocol_base_url, read_multimodal_overrides, read_protocol_overrides,
    write_multimodal_setting, write_protocol_override,
};
use pigu_providers::{
    DiscoveredModel, derive_provider_id, derive_provider_name, fallback_models_for_endpoint,
    fetch_remote_models, refresh_agy_models_cache, refresh_local_cli_api_models_cache, strip_jsonc,
};
use pigu_pty::git::{DiffOptions, vcs_diff};
use pigu_pty::skill::discover_skills;
use pigu_schema::api::{ApiErrorBody, LocationResponse, RpcCallInput, RpcCallOutput};
use pigu_schema::event::event_types;
use pigu_schema::session::{ExternalSourceApp, InboxDelivery, SessionPromptInput};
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

/// `GET /api/config`: returns loaded Pigu configuration documents (global + project-scoped, JSONC-aware).
pub async fn config_get(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    uri: Uri,
) -> HandlerResult<impl IntoResponse> {
    let dir = resolve_dir(&state, &uri, &headers);
    let legacy_path = state
        .config()
        .home_dir
        .join(".config")
        .join("opencode")
        .join("opencode.json");
    let compat_path = state.config().config_dir.join("opencode.json");
    let cfg_path = state.config().config_dir.join("pigu.json");
    let project_root = std::path::PathBuf::from(&dir);
    let project_opencode = project_root.join("opencode.json");
    let project_pigu = project_root.join("pigu.json");

    let mut seen = std::collections::BTreeSet::new();
    let mut entries = Vec::new();
    for path in [
        legacy_path,
        compat_path,
        cfg_path,
        project_opencode,
        project_pigu,
    ] {
        let key = path.display().to_string();
        if !seen.insert(key.clone()) {
            continue;
        }
        if let Ok(raw) = std::fs::read_to_string(&path)
            && let Ok(mut info) = serde_json::from_str::<Value>(&strip_jsonc(&raw))
            && let Some(obj) = info.as_object_mut()
        {
            // Expose v2 `providers` mirror when a legacy config only defines v1 `provider`.
            if !obj.contains_key("providers")
                && let Some(v1_prov) = obj.get("provider").cloned()
                && v1_prov.is_object()
            {
                obj.insert("providers".to_owned(), v1_prov);
            }
            entries.push(json!({
                "type": "document",
                "path": key,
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
    headers: HeaderMap,
    uri: Uri,
    Json(patch): Json<Value>,
) -> HandlerResult<StatusCode> {
    let dir = resolve_dir(&state, &uri, &headers);
    let cfg_dir = state.config().config_dir.clone();
    let cfg_path = cfg_dir.join("pigu.json");
    let mut doc = read_primary_pigu_config_doc(&state);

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
    std::fs::write(&cfg_path, format!("{serialized}\n"))
        .map_err(|e| ApiError::unavailable("pigu-config", e.to_string()))?;

    state.reload_providers(Some(&dir));
    Ok(StatusCode::NO_CONTENT)
}

fn read_primary_pigu_config_doc(state: &PiguServerState) -> Value {
    let cfg_dir = &state.config().config_dir;
    let candidates = [
        cfg_dir.join("pigu.json"),
        cfg_dir.join("opencode.json"),
        state
            .config()
            .home_dir
            .join(".config")
            .join("opencode")
            .join("opencode.json"),
    ];
    for path in candidates {
        if let Ok(raw) = std::fs::read_to_string(&path)
            && let Ok(doc) = serde_json::from_str::<Value>(&strip_jsonc(&raw))
            && doc.is_object()
        {
            return doc;
        }
    }
    json!({})
}

// ============================================================================
// 2. Commands, Plugins, Usage Limits, References, Shells, Media, Pairing
// ============================================================================

/// `GET /api/command`: built-in Pigu slash command catalog.
///
/// Note: `/compact` is registered as a first-class built-in session command on the desktop
/// client (`POST /api/session/{id}/compact`), so omitting it here avoids duplicate `/compact`
/// entries while `session_command` still handles `compact` for direct API callers.
pub async fn command_list(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    uri: Uri,
) -> HandlerResult<impl IntoResponse> {
    let dir = resolve_dir(&state, &uri, &headers);
    let cmds = vec![
        json!({ "name": "review", "description": "Review changes [commit|branch|pr], defaults to uncommitted" }),
        json!({ "name": "init", "description": "Create or update AGENTS.md for this workspace" }),
        json!({ "name": "plan", "description": "Create a structured step-by-step plan before modifying code" }),
        json!({ "name": "goal", "description": "Run a long-horizon goal iteratively until verified complete" }),
        json!({ "name": "help", "description": "Show Pigu usage tips, slash commands, and keyboard shortcuts" }),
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

struct ManagedShell {
    id: String,
    command: String,
    directory: String,
    cwd: String,
    status: String,
    exit_code: Option<i32>,
    metadata: Value,
    started_at: i64,
    completed_at: Option<i64>,
    output: std::sync::Arc<RwLock<String>>,
    truncated: std::sync::Arc<std::sync::atomic::AtomicBool>,
    cancel: tokio_util::sync::CancellationToken,
}

impl ManagedShell {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "command": self.command,
            "cwd": self.cwd,
            "directory": self.directory,
            "status": self.status,
            "exit": self.exit_code,
            "metadata": self.metadata,
            "time": {
                "started": self.started_at,
                "completed": self.completed_at,
            },
        })
    }
}

static BG_SHELLS: LazyLock<RwLock<BTreeMap<String, ManagedShell>>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));

/// Request body for `POST /api/shell`.
#[derive(Debug, Deserialize)]
pub struct BackgroundShellCreateInput {
    /// Shell command to execute in the background.
    pub command: String,
    /// Optional working directory override.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Optional timeout in milliseconds.
    #[serde(default)]
    pub timeout: Option<u64>,
    /// Optional caller metadata (e.g. `{ sessionID, partID }`).
    #[serde(default)]
    pub metadata: Option<Value>,
}

/// Query parameters for `GET /api/shell/{shell_id}/output`.
#[derive(Debug, Default, Deserialize)]
pub struct ShellOutputQuery {
    /// Byte offset cursor from previous poll.
    #[serde(default)]
    pub cursor: Option<usize>,
}

/// `GET /api/shell`: lists background shells scoped to the requested directory.
pub async fn shell_list(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    uri: Uri,
) -> HandlerResult<impl IntoResponse> {
    let dir = resolve_dir(&state, &uri, &headers);
    let items: Vec<Value> = BG_SHELLS
        .read()
        .map(|g| {
            g.values()
                .filter(|s| s.directory == dir)
                .map(ManagedShell::to_json)
                .collect()
        })
        .unwrap_or_default();
    Ok(Json(LocationResponse::new(dir, items)))
}

/// `POST /api/shell`: spawns a tracked background shell command in `dir`.
pub async fn shell_create(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    uri: Uri,
    Json(input): Json<BackgroundShellCreateInput>,
) -> HandlerResult<impl IntoResponse> {
    let dir = resolve_dir(&state, &uri, &headers);
    let command = input.command.trim().to_owned();
    if command.is_empty() {
        return Err(ApiError::invalid_request(
            "command is required",
            Some("command"),
        ));
    }
    let cwd = input
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| dir.clone(), ToOwned::to_owned);
    let metadata = match input.metadata {
        Some(Value::Object(map)) => Value::Object(map),
        _ => json!({}),
    };
    let timeout_ms = input.timeout.filter(|&ms| ms > 0);
    let id = format!("shl_{}", Uuid::new_v4().simple());
    let now = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis()),
    )
    .unwrap_or(i64::MAX);
    let output_buf = std::sync::Arc::new(RwLock::new(String::new()));
    let truncated = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancel = tokio_util::sync::CancellationToken::new();
    let entry = ManagedShell {
        id: id.clone(),
        command: command.clone(),
        directory: dir.clone(),
        cwd: cwd.clone(),
        status: "running".to_owned(),
        exit_code: None,
        metadata,
        started_at: now,
        completed_at: None,
        output: std::sync::Arc::clone(&output_buf),
        truncated: std::sync::Arc::clone(&truncated),
        cancel: cancel.clone(),
    };
    let wire = entry.to_json();
    if let Ok(mut guard) = BG_SHELLS.write() {
        guard.insert(id.clone(), entry);
    }
    if let Some(engine) = state.engine() {
        engine
            .bus()
            .publish(event_types::SHELL_CREATED, Some(&dir), wire.clone());
    }

    let id_task = id.clone();
    let dir_task = dir.clone();
    let cwd_task = cwd;
    let state_task = state.clone();
    tokio::spawn(async move {
        let mut cmd = if cfg!(windows) {
            let mut c = tokio::process::Command::new("cmd.exe");
            c.args(["/C", &command]);
            #[cfg(windows)]
            c.creation_flags(0x0800_0000);
            c
        } else {
            let mut c = tokio::process::Command::new("/bin/sh");
            c.args(["-lc", &command]);
            #[cfg(unix)]
            c.process_group(0);
            c
        };
        cmd.current_dir(&cwd_task)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let (status_str, exit_code) = match cmd.spawn() {
            Ok(mut child) => {
                let mut stdout_opt = child.stdout.take();
                let mut stderr_opt = child.stderr.take();
                let out_clone_1 = std::sync::Arc::clone(&output_buf);
                let trunc_1 = std::sync::Arc::clone(&truncated);
                let out_clone_2 = std::sync::Arc::clone(&output_buf);
                let trunc_2 = std::sync::Arc::clone(&truncated);
                let t1 = tokio::spawn(async move {
                    if let Some(mut reader) = stdout_opt.take() {
                        use tokio::io::AsyncReadExt;
                        let mut buf = [0u8; 4096];
                        while let Ok(n) = reader.read(&mut buf).await {
                            if n == 0 {
                                break;
                            }
                            if let Ok(mut dst) = out_clone_1.write() {
                                if dst.len() < 262_144 {
                                    dst.push_str(&String::from_utf8_lossy(&buf[..n]));
                                } else {
                                    trunc_1.store(true, std::sync::atomic::Ordering::Relaxed);
                                }
                            }
                        }
                    }
                });
                let t2 = tokio::spawn(async move {
                    if let Some(mut reader) = stderr_opt.take() {
                        use tokio::io::AsyncReadExt;
                        let mut buf = [0u8; 4096];
                        while let Ok(n) = reader.read(&mut buf).await {
                            if n == 0 {
                                break;
                            }
                            if let Ok(mut dst) = out_clone_2.write() {
                                if dst.len() < 262_144 {
                                    dst.push_str(&String::from_utf8_lossy(&buf[..n]));
                                } else {
                                    trunc_2.store(true, std::sync::atomic::Ordering::Relaxed);
                                }
                            }
                        }
                    }
                });
                let timeout_fut = async move {
                    match timeout_ms {
                        Some(ms) => tokio::time::sleep(std::time::Duration::from_millis(ms)).await,
                        None => std::future::pending::<()>().await,
                    }
                };
                let wait_res = tokio::select! {
                    () = cancel.cancelled() => {
                        let _ = child.kill().await;
                        ("killed".to_owned(), None)
                    }
                    () = timeout_fut => {
                        let _ = child.kill().await;
                        ("timeout".to_owned(), None)
                    }
                    res = child.wait() => match res {
                        Ok(st) => ("exited".to_owned(), st.code()),
                        Err(_) => ("exited".to_owned(), Some(1)),
                    }
                };
                let _ = t1.await;
                let _ = t2.await;
                wait_res
            }
            Err(err) => {
                if let Ok(mut dst) = output_buf.write() {
                    let _ = std::fmt::Write::write_fmt(
                        &mut *dst,
                        format_args!("failed to spawn command: {err}\n"),
                    );
                }
                ("exited".to_owned(), Some(1))
            }
        };
        let done_at = i64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis()),
        )
        .unwrap_or(i64::MAX);
        let exited_wire = if let Ok(mut guard) = BG_SHELLS.write()
            && let Some(item) = guard.get_mut(&id_task)
        {
            item.status = status_str;
            item.exit_code = exit_code;
            item.completed_at = Some(done_at);
            Some(item.to_json())
        } else {
            None
        };
        if let Some(payload) = exited_wire
            && let Some(engine) = state_task.engine()
        {
            engine
                .bus()
                .publish(event_types::SHELL_EXITED, Some(&dir_task), payload);
        }
    });

    Ok(Json(LocationResponse::new(dir, wire)))
}

/// `GET /api/shell/{shell_id}`
pub async fn shell_get(
    State(state): State<PiguServerState>,
    AxumPath(shell_id): AxumPath<String>,
    headers: HeaderMap,
    uri: Uri,
) -> HandlerResult<impl IntoResponse> {
    let dir = resolve_dir(&state, &uri, &headers);
    let found = BG_SHELLS
        .read()
        .ok()
        .and_then(|g| g.get(&shell_id).map(ManagedShell::to_json))
        .ok_or_else(|| ApiError::not_found(format!("Shell not found: {shell_id}")))?;
    Ok(Json(LocationResponse::new(dir, found)))
}

/// `GET /api/shell/{shell_id}/output`
pub async fn shell_output(
    State(state): State<PiguServerState>,
    AxumPath(shell_id): AxumPath<String>,
    Query(query): Query<ShellOutputQuery>,
    headers: HeaderMap,
    uri: Uri,
) -> HandlerResult<impl IntoResponse> {
    let dir = resolve_dir(&state, &uri, &headers);
    let (full_output, is_truncated) = BG_SHELLS
        .read()
        .ok()
        .and_then(|g| {
            g.get(&shell_id).and_then(|s| {
                s.output.read().ok().map(|o| {
                    (
                        o.clone(),
                        s.truncated.load(std::sync::atomic::Ordering::Relaxed),
                    )
                })
            })
        })
        .ok_or_else(|| ApiError::not_found(format!("Shell not found: {shell_id}")))?;
    let total_size = full_output.len();
    let req_cursor = query.cursor.unwrap_or(0).min(total_size);
    let mut start = req_cursor;
    while start < total_size && !full_output.is_char_boundary(start) {
        start += 1;
    }
    let slice = &full_output[start..];
    Ok(Json(LocationResponse::new(
        dir,
        json!({
            "output": slice,
            "cursor": total_size,
            "size": total_size,
            "truncated": is_truncated,
        }),
    )))
}

/// `DELETE /api/shell/{shell_id}`
pub async fn shell_remove(
    State(state): State<PiguServerState>,
    AxumPath(shell_id): AxumPath<String>,
) -> HandlerResult<StatusCode> {
    let removed = BG_SHELLS.write().ok().and_then(|mut g| g.remove(&shell_id));
    if let Some(shell) = removed {
        shell.cancel.cancel();
        if let Some(engine) = state.engine() {
            engine.bus().publish(
                event_types::SHELL_DELETED,
                Some(&shell.directory),
                json!({ "id": shell.id, "shellID": shell.id }),
            );
        }
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found(format!("Shell not found: {shell_id}")))
    }
}

/// `GET /api/websearch/provider`: lists built-in web search providers.
pub async fn websearch_providers(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    uri: Uri,
) -> HandlerResult<impl IntoResponse> {
    let dir = resolve_dir(&state, &uri, &headers);
    Ok(Json(LocationResponse::new(
        dir,
        vec![json!({
            "id": "duckduckgo",
            "name": "DuckDuckGo",
            "available": true,
        })],
    )))
}

/// Request body for `POST /api/websearch`.
#[derive(Debug, Deserialize)]
pub struct WebSearchQueryInput {
    /// Search query string.
    pub query: String,
    /// Optional maximum result count (default 8, max 15).
    #[serde(default)]
    pub limit: Option<usize>,
}

/// `POST /api/websearch`: performs a lightweight `DuckDuckGo` web search and returns structured results.
pub async fn websearch_query(
    State(state): State<PiguServerState>,
    headers: HeaderMap,
    uri: Uri,
    Json(input): Json<WebSearchQueryInput>,
) -> HandlerResult<impl IntoResponse> {
    let dir = resolve_dir(&state, &uri, &headers);
    let query = input.query.trim();
    if query.is_empty() {
        return Err(ApiError::invalid_request(
            "query is required",
            Some("query"),
        ));
    }
    let limit = input.limit.unwrap_or(8).clamp(1, 15);
    let client = state
        .engine()
        .map(|e| e.providers().http_client().clone())
        .ok_or_else(|| ApiError::unavailable("websearch", "HTTP client unavailable"))?;
    let endpoint =
        url::Url::parse_with_params("https://html.duckduckgo.com/html/", &[("q", query)])
            .map_err(|e| ApiError::unavailable("websearch", e.to_string()))?;
    let resp = client
        .get(endpoint)
        .timeout(std::time::Duration::from_secs(15))
        .header("user-agent", "Mozilla/5.0 Pigu/1.2")
        .send()
        .await
        .map_err(|e| {
            ApiError::unavailable("websearch", format!("websearch request failed: {e}"))
        })?;
    let html = resp
        .text()
        .await
        .map_err(|e| ApiError::unavailable("websearch", e.to_string()))?;
    let results = extract_ddg_results(&html, limit);
    Ok(Json(LocationResponse::new(
        dir,
        json!({
            "provider": "duckduckgo",
            "query": query,
            "results": results,
        }),
    )))
}

fn extract_ddg_results(html: &str, limit: usize) -> Vec<Value> {
    let mut out = Vec::new();
    let mut rest = html;
    while out.len() < limit {
        let Some(pos) = rest.find("class=\"result__a\"") else {
            break;
        };
        let slice = &rest[pos..];
        let Some(href_pos) = slice.find("href=\"") else {
            rest = &slice[17..];
            continue;
        };
        let after_href = &slice[href_pos + 6..];
        let Some(href_end) = after_href.find('"') else {
            break;
        };
        let url_str = &after_href[..href_end];
        let Some(gt_pos) = after_href[href_end..].find('>') else {
            break;
        };
        let after_gt = &after_href[href_end + gt_pos + 1..];
        let Some(close_a) = after_gt.find("</a>") else {
            break;
        };
        let raw_title = &after_gt[..close_a];
        let title = strip_simple_html(raw_title);
        if !title.is_empty() && !url_str.is_empty() {
            out.push(json!({
                "title": title,
                "url": url_str,
                "snippet": "",
            }));
        }
        rest = &after_gt[close_a + 4..];
    }
    out
}

fn strip_simple_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// `GET /api/experimental/media/{hash}`: serves stored content-addressed media blobs from SQLite `blob`.
pub async fn media_get(
    State(state): State<PiguServerState>,
    AxumPath(hash): AxumPath<String>,
) -> HandlerResult<axum::response::Response> {
    let db = state
        .db()
        .ok_or_else(|| ApiError::unavailable("pigu-db", "Database not available"))?;
    let clean_hash = hash.trim().strip_prefix("media:").unwrap_or(hash.trim());
    let Some((mime, bytes)) = db.get_blob(clean_hash)? else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            ApiErrorBody::FileNotFoundError {
                message: format!("Media blob not found: {hash}"),
                path: hash,
            },
        ));
    };
    let content_type = axum::http::HeaderValue::from_str(&mime)
        .unwrap_or_else(|_| axum::http::HeaderValue::from_static("application/octet-stream"));
    let cache = axum::http::HeaderValue::from_static("public, max-age=31536000, immutable");
    Ok((
        StatusCode::OK,
        [
            (axum::http::header::CONTENT_TYPE, content_type),
            (axum::http::header::CACHE_CONTROL, cache),
        ],
        bytes,
    )
        .into_response())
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

/// `POST /api/rpc/{pigu,opencode}.goal/{method}`: persists per-session `/goal` state in SQLite KV
/// and emits `rpc.opencode.goal.changed` on mutations.
pub async fn goal_rpc(
    State(state): State<PiguServerState>,
    AxumPath(method): AxumPath<String>,
    headers: HeaderMap,
    uri: Uri,
    Json(payload): Json<RpcCallInput>,
) -> HandlerResult<Json<RpcCallOutput>> {
    let dir = resolve_dir(&state, &uri, &headers);
    let input = payload.input.unwrap_or_else(|| json!({}));
    let session_id = input
        .get("sessionID")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let kv_key = format!("pigu:goal:{session_id}");
    match method.as_str() {
        "get" => {
            let stored = state
                .db()
                .and_then(|db| db.kv_get(&kv_key).ok().flatten())
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .unwrap_or(Value::Null);
            Ok(Json(RpcCallOutput {
                output: Some(stored),
            }))
        }
        "set" | "start" | "upsert" | "update" => {
            let goal_val = input.get("goal").cloned().unwrap_or_else(|| input.clone());
            if let Some(db) = state.db()
                && let Ok(encoded) = serde_json::to_string(&goal_val)
            {
                let _ = db.kv_set(&kv_key, &encoded);
            }
            if let Some(engine) = state.engine() {
                engine.bus().publish(
                    event_types::GOAL_CHANGED,
                    Some(&dir),
                    json!({ "sessionID": session_id, "goal": goal_val }),
                );
            }
            Ok(Json(RpcCallOutput {
                output: Some(goal_val),
            }))
        }
        "clear" | "stop" | "cancel" | "remove" => {
            if let Some(db) = state.db() {
                let _ = db.kv_set(&kv_key, "null");
            }
            if let Some(engine) = state.engine() {
                engine.bus().publish(
                    event_types::GOAL_CHANGED,
                    Some(&dir),
                    json!({ "sessionID": session_id, "goal": Value::Null }),
                );
            }
            Ok(Json(RpcCallOutput {
                output: Some(Value::Null),
            }))
        }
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

fn load_sandbox_items(state: &PiguServerState, session_id: &str) -> Vec<Value> {
    if let Ok(guard) = SANDBOX_STORE.read()
        && let Some(items) = guard.get(session_id)
    {
        return items.clone();
    }
    if let Some(db) = state.db()
        && let Ok(Some(raw)) = db.kv_get(&format!("pigu:sandbox:{session_id}"))
        && let Ok(items) = serde_json::from_str::<Vec<Value>>(&raw)
    {
        if let Ok(mut guard) = SANDBOX_STORE.write() {
            guard.insert(session_id.to_owned(), items.clone());
        }
        return items;
    }
    Vec::new()
}

fn persist_sandbox_items(state: &PiguServerState, session_id: &str, items: &[Value]) {
    if let Some(db) = state.db()
        && let Ok(encoded) = serde_json::to_string(items)
    {
        let _ = db.kv_set(&format!("pigu:sandbox:{session_id}"), &encoded);
    }
}

/// `POST /api/rpc/{pigu,opencode}.sandbox/{method}`: handles live HTML/JSX/TSX/SVG Sandbox items
/// with SQLite KV persistence and real-time `rpc.opencode.sandbox.changed` events.
pub async fn sandbox_rpc(
    State(state): State<PiguServerState>,
    AxumPath(method): AxumPath<String>,
    headers: HeaderMap,
    uri: Uri,
    Json(payload): Json<RpcCallInput>,
) -> HandlerResult<Json<RpcCallOutput>> {
    let dir = resolve_dir(&state, &uri, &headers);
    let input = payload.input.unwrap_or_else(|| json!({}));
    let session_id = input
        .get("sessionID")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();

    match method.as_str() {
        "list" => {
            let items = load_sandbox_items(&state, &session_id);
            Ok(Json(RpcCallOutput {
                output: Some(Value::Array(items)),
            }))
        }
        "get" => {
            let id = input.get("id").and_then(Value::as_str).unwrap_or_default();
            let found = load_sandbox_items(&state, &session_id)
                .into_iter()
                .find(|item| item.get("id").and_then(Value::as_str) == Some(id))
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
            let mut list = load_sandbox_items(&state, &session_id);
            if let Some(existing) = list
                .iter_mut()
                .find(|x| x.get("id").and_then(Value::as_str) == Some(id.as_str()))
            {
                *existing = item.clone();
            } else {
                list.push(item.clone());
            }
            if let Ok(mut guard) = SANDBOX_STORE.write() {
                guard.insert(session_id.clone(), list.clone());
            }
            persist_sandbox_items(&state, &session_id, &list);
            if let Some(engine) = state.engine() {
                engine.bus().publish(
                    event_types::SANDBOX_CHANGED,
                    Some(&dir),
                    json!({ "sessionID": session_id, "id": id, "item": item }),
                );
            }
            Ok(Json(RpcCallOutput { output: Some(item) }))
        }
        "remove" => {
            let id = input.get("id").and_then(Value::as_str).unwrap_or_default();
            let mut list = load_sandbox_items(&state, &session_id);
            let before = list.len();
            list.retain(|x| x.get("id").and_then(Value::as_str) != Some(id));
            let removed = list.len() != before;
            if let Ok(mut guard) = SANDBOX_STORE.write() {
                guard.insert(session_id.clone(), list.clone());
            }
            if removed {
                persist_sandbox_items(&state, &session_id, &list);
                if let Some(engine) = state.engine() {
                    engine.bus().publish(
                        event_types::SANDBOX_CHANGED,
                        Some(&dir),
                        json!({ "sessionID": session_id, "id": id, "removed": true }),
                    );
                }
            }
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
    /// Optional form answers (e.g. `{ baseURL }`).
    #[serde(default)]
    pub answer: Option<Value>,
    /// Optional extra metadata.
    #[serde(default)]
    pub metadata: Option<Value>,
}

/// `POST /api/integration/{integration_id}/connect/key`
pub async fn integration_connect_key(
    State(state): State<PiguServerState>,
    AxumPath(integration_id): AxumPath<String>,
    headers: HeaderMap,
    uri: Uri,
    Json(payload): Json<ConnectKeyPayload>,
) -> HandlerResult<StatusCode> {
    let dir = resolve_dir(&state, &uri, &headers);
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
    let mut stored_obj = json!({ "type": "key", "key": key });
    if let Some(meta) = payload.metadata.or(payload.answer)
        && meta.is_object()
        && let Some(obj) = stored_obj.as_object_mut()
    {
        obj.insert("metadata".to_owned(), meta);
    }
    db.set_credential(
        &cred_id,
        label,
        &stored_obj.to_string(),
        Some(&integration_id),
    )?;
    db.activate_credential(&cred_id)?;

    state.reload_providers(Some(&dir));
    // Immediately probe `/models` for the connected cloud provider so users see all models
    // available to their API key (not just the starter fallback list).
    if let Some(engine) = state.engine()
        && let Some(ep) = engine.providers().cloud_endpoint(&integration_id)
    {
        let discovered =
            fetch_remote_models(engine.providers().http_client(), &ep.base_url, &ep.api_key).await;
        let _ = engine.providers().merge_discovered_models(
            &integration_id,
            &state.config().config_dir,
            &discovered,
        );
    }
    if let Some(engine) = state.engine() {
        engine
            .bus()
            .publish(event_types::INTEGRATION_UPDATED, Some(&dir), json!({}));
        engine
            .bus()
            .publish(event_types::CREDENTIAL_UPDATED, Some(&dir), json!({}));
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
    headers: HeaderMap,
    uri: Uri,
    Json(payload): Json<CredentialCreatePayload>,
) -> HandlerResult<impl IntoResponse> {
    let dir = resolve_dir(&state, &uri, &headers);

    // Intercept Pigu custom provider management actions sent via Settings -> Providers / Protocol / Modality UI.
    if payload.integration_id == "pigu"
        && let Some(meta) = payload.value.get("metadata").and_then(Value::as_object)
        && let Some(action) = meta.get("piguAction").and_then(Value::as_str)
    {
        let api_key = payload
            .value
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or_default();
        handle_pigu_provider_action(&state, &dir, action, api_key, meta).await?;
        let id = payload
            .id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("cred_{}", Uuid::new_v4().simple()));
        let label = payload
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("pigu")
            .to_owned();
        return Ok(Json(json!({
            "data": {
                "id": id,
                "integrationID": payload.integration_id,
                "label": label,
                "active": true,
                "value": payload.value,
            }
        })));
    }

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
    state.reload_providers(Some(&dir));
    if let Some(engine) = state.engine()
        && let Some(ep) = engine.providers().cloud_endpoint(&payload.integration_id)
    {
        let discovered =
            fetch_remote_models(engine.providers().http_client(), &ep.base_url, &ep.api_key).await;
        let _ = engine.providers().merge_discovered_models(
            &payload.integration_id,
            &state.config().config_dir,
            &discovered,
        );
    }
    if let Some(engine) = state.engine() {
        engine
            .bus()
            .publish(event_types::INTEGRATION_UPDATED, Some(&dir), json!({}));
        engine
            .bus()
            .publish(event_types::CREDENTIAL_UPDATED, Some(&dir), json!({}));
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

async fn handle_pigu_provider_action(
    state: &PiguServerState,
    dir: &str,
    action: &str,
    api_key_raw: &str,
    meta: &serde_json::Map<String, Value>,
) -> HandlerResult<()> {
    let config_dir = state.config().config_dir.clone();
    let cfg_path = config_dir.join("pigu.json");
    let meta_str = |k: &str| {
        meta.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    };

    match action {
        "set-model-protocol" => {
            if let (Some(pid), Some(mid)) = (meta_str("providerID"), meta_str("modelID")) {
                let key = format!("{pid}/{mid}");
                let proto = meta_str("protocol")
                    .or_else(|| Some(api_key_raw.trim().to_owned()))
                    .and_then(|raw| parse_protocol_str(&raw));
                let _ = write_protocol_override(&config_dir, &key, proto);
                // Also mirror into pigu.json if the provider/model exists there.
                let mut doc = read_primary_pigu_config_doc(state);
                let root_key = if doc.get("providers").is_some_and(Value::is_object)
                    && !doc.get("provider").is_some_and(Value::is_object)
                {
                    "providers"
                } else {
                    "provider"
                };
                if let Some(prov) = doc
                    .get_mut(root_key)
                    .and_then(Value::as_object_mut)
                    .and_then(|p| p.get_mut(&pid))
                    .and_then(Value::as_object_mut)
                {
                    let base_url = prov
                        .get("options")
                        .or_else(|| prov.get("settings"))
                        .and_then(|o| o.get("baseURL"))
                        .and_then(Value::as_str)
                        .map(normalize_base_url)
                        .unwrap_or_default();
                    if let Some(model_entry) = prov
                        .get_mut("models")
                        .and_then(Value::as_object_mut)
                        .and_then(|m| m.get_mut(&mid))
                        .and_then(Value::as_object_mut)
                    {
                        let eff_proto = proto.unwrap_or_else(|| {
                            detect_model_protocol(&mid, (!base_url.is_empty()).then_some(&base_url))
                        });
                        let target_url = protocol_base_url(&base_url, eff_proto);
                        let settings = model_entry
                            .entry("settings".to_owned())
                            .or_insert_with(|| json!({}));
                        if let Some(s) = settings.as_object_mut() {
                            s.insert(
                                "piguProtocol".to_owned(),
                                Value::String(eff_proto.as_str().to_owned()),
                            );
                            if !target_url.is_empty() {
                                s.insert("baseURL".to_owned(), Value::String(target_url));
                            }
                        }
                        write_pigu_config_doc(&config_dir, &cfg_path, &doc)?;
                    }
                }
            }
            state.reload_providers(Some(dir));
            if let Some(engine) = state.engine() {
                engine
                    .bus()
                    .publish(event_types::CREDENTIAL_UPDATED, Some(dir), json!({}));
            }
            return Ok(());
        }
        "set-model-modality" => {
            if let (Some(pid), Some(mid)) = (meta_str("providerID"), meta_str("modelID")) {
                let key = format!("{pid}/{mid}");
                let val = meta_str("modality")
                    .or_else(|| Some(api_key_raw.trim().to_owned()))
                    .filter(|s| {
                        !s.eq_ignore_ascii_case("default") && !s.eq_ignore_ascii_case("auto")
                    });
                let _ = write_multimodal_setting(
                    &config_dir,
                    "set-model-modality",
                    &key,
                    val.as_deref(),
                );
            }
            state.reload_providers(Some(dir));
            if let Some(engine) = state.engine() {
                engine
                    .bus()
                    .publish(event_types::CREDENTIAL_UPDATED, Some(dir), json!({}));
            }
            return Ok(());
        }
        "set-modality-default" => {
            if let Some(modality) = meta_str("modality") {
                let val = match (meta_str("providerID"), meta_str("modelID")) {
                    (Some(pid), Some(mid)) => Some(format!("{pid}/{mid}")),
                    _ => None,
                };
                let _ = write_multimodal_setting(
                    &config_dir,
                    "set-modality-default",
                    &modality,
                    val.as_deref(),
                );
            }
            state.reload_providers(Some(dir));
            if let Some(engine) = state.engine() {
                engine
                    .bus()
                    .publish(event_types::CREDENTIAL_UPDATED, Some(dir), json!({}));
            }
            return Ok(());
        }
        "toggle-dsh-plugin" => {
            let plugin_name = meta_str("providerID").or_else(|| meta_str("name"));
            if let Some(name) = plugin_name {
                let enabled = api_key_raw.trim() != "disabled";
                let dsh_cfg = state
                    .config()
                    .home_dir
                    .join(".deepseek-harness")
                    .join("plugins.json");
                let mut doc = std::fs::read_to_string(&dsh_cfg)
                    .ok()
                    .and_then(|r| serde_json::from_str::<Value>(&r).ok())
                    .filter(Value::is_object)
                    .unwrap_or_else(|| json!({}));
                if let Some(obj) = doc.as_object_mut() {
                    obj.insert(name, Value::Bool(enabled));
                }
                if let Some(parent) = dsh_cfg.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Ok(s) = serde_json::to_string_pretty(&doc) {
                    let _ = std::fs::write(&dsh_cfg, format!("{s}\n"));
                }
            }
            state.reload_providers(Some(dir));
            return Ok(());
        }
        "delete" => {
            if let Some(target_id) = meta_str("providerID") {
                if let Some(db) = state.db()
                    && let Ok(creds) = db.list_credentials()
                {
                    for (c, _) in creds {
                        if c.integration_id.as_deref() == Some(target_id.as_str()) {
                            let _ = db.delete_credential(&c.id);
                        }
                    }
                }
                let mut doc = read_primary_pigu_config_doc(state);
                if let Some(root) = doc.as_object_mut() {
                    for section in ["provider", "providers"] {
                        if let Some(map) = root.get_mut(section).and_then(Value::as_object_mut) {
                            map.remove(&target_id);
                        }
                    }
                    if root
                        .get("model")
                        .and_then(Value::as_str)
                        .is_some_and(|m| m.starts_with(&format!("{target_id}/")))
                    {
                        root.remove("model");
                    }
                }
                write_pigu_config_doc(&config_dir, &cfg_path, &doc)?;
                // Remove per-model protocol overrides for the deleted provider.
                for key in read_protocol_overrides(&config_dir).into_keys() {
                    if key.starts_with(&format!("{target_id}/")) {
                        let _ = write_protocol_override(&config_dir, &key, None);
                    }
                }
                for key in read_multimodal_overrides(&config_dir).into_keys() {
                    if key.starts_with(&format!("{target_id}/")) {
                        let _ =
                            write_multimodal_setting(&config_dir, "set-model-modality", &key, None);
                    }
                }
            }
            state.reload_providers(Some(dir));
            if let Some(engine) = state.engine() {
                engine
                    .bus()
                    .publish(event_types::INTEGRATION_UPDATED, Some(dir), json!({}));
                engine
                    .bus()
                    .publish(event_types::CREDENTIAL_UPDATED, Some(dir), json!({}));
            }
            return Ok(());
        }
        "refresh" => {
            let pid = meta_str("providerID");
            if pid.is_none()
                || pid.as_deref() == Some("local")
                || pid.as_deref().is_some_and(|s| s.starts_with("local:"))
            {
                if matches!(
                    pid.as_deref(),
                    None | Some("local" | "local:agy" | "local:antigravity")
                ) {
                    let _ = refresh_agy_models_cache(&state.config().home_dir).await;
                }
                if let Some(engine) = state.engine() {
                    let _ = refresh_local_cli_api_models_cache(
                        engine.providers().http_client(),
                        &state.config().home_dir,
                        pid.as_deref(),
                    )
                    .await;
                }
                state.reload_providers(Some(dir));
                if let Some(engine) = state.engine() {
                    engine
                        .bus()
                        .publish(event_types::CREDENTIAL_UPDATED, Some(dir), json!({}));
                }
                return Ok(());
            }
            // Fall through to upsert/refresh discovery flow below.
        }
        "upsert" => {}
        _ => {
            state.reload_providers(Some(dir));
            return Ok(());
        }
    }

    // Shared `upsert` & cloud `refresh` flow: discover `/models`, write `pigu.json`, reload registry.
    let mut doc = read_primary_pigu_config_doc(state);
    let root_key = if doc.get("providers").is_some_and(Value::is_object)
        && !doc.get("provider").is_some_and(Value::is_object)
    {
        "providers"
    } else {
        "provider"
    };

    let initial_pid = meta_str("providerID");
    let existing_entry = initial_pid.as_deref().and_then(|pid| {
        doc.get("provider")
            .and_then(|p| p.get(pid))
            .or_else(|| doc.get("providers").and_then(|p| p.get(pid)))
            .cloned()
    });
    let existing_opts = existing_entry.as_ref().and_then(|e| {
        e.get("options")
            .or_else(|| e.get("settings"))
            .and_then(Value::as_object)
    });
    let registry_endpoint = initial_pid
        .as_deref()
        .and_then(|pid| state.engine()?.providers().cloud_endpoint(pid));
    let saved_base_url = existing_opts
        .and_then(|o| o.get("baseURL").or_else(|| o.get("baseUrl")))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| registry_endpoint.as_ref().map(|ep| ep.base_url.clone()));
    let saved_key = existing_opts
        .and_then(|o| o.get("apiKey"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            registry_endpoint
                .as_ref()
                .map(|ep| ep.api_key.clone())
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_default();
    let saved_name = existing_entry
        .as_ref()
        .and_then(|e| e.get("name"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    let raw_base = meta_str("baseURL")
        .or(saved_base_url)
        .or_else(|| {
            initial_pid
                .as_deref()
                .and_then(|pid| state.engine()?.providers().get_provider(pid)?.base_url)
        })
        .unwrap_or_default();
    let base_url = normalize_base_url(&raw_base);
    if base_url.is_empty() {
        state.reload_providers(Some(dir));
        return Ok(());
    }

    let name = meta_str("name")
        .or(saved_name)
        .unwrap_or_else(|| derive_provider_name(&base_url));
    let target_id = initial_pid.unwrap_or_else(|| {
        let slug = derive_provider_id(&name, &base_url);
        let reserved = [
            "openai",
            "anthropic",
            "google",
            "deepseek",
            "openrouter",
            "ollama",
            "pigu",
            "local",
            "native-cli",
        ];
        let exists_in_doc = doc
            .get(root_key)
            .and_then(Value::as_object)
            .is_some_and(|m| m.contains_key(&slug));
        if reserved.contains(&slug.as_str()) && !exists_in_doc {
            format!("{slug}-api")
        } else {
            slug
        }
    });
    let effective_key = if !api_key_raw.trim().is_empty() && api_key_raw.trim() != "__delete__" {
        api_key_raw.trim().to_owned()
    } else {
        saved_key
    };
    let multimodal_only = meta
        .get("multimodalOnly")
        .and_then(|v| v.as_bool().or_else(|| v.as_str().map(|s| s == "true")))
        .unwrap_or(false)
        || existing_opts
            .and_then(|o| o.get("piguMultimodalOnly"))
            .and_then(Value::as_bool)
            .unwrap_or(false);

    let discovered = if let Some(engine) = state.engine() {
        fetch_remote_models(engine.providers().http_client(), &base_url, &effective_key).await
    } else {
        Vec::new()
    };

    let explicit_ids: Vec<String> = meta_str("customModels")
        .unwrap_or_default()
        .split([',', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();

    let mut merged: Vec<DiscoveredModel> = discovered;
    for extra in explicit_ids {
        if !merged.iter().any(|m| m.id == extra) {
            merged.push(DiscoveredModel {
                id: extra.clone(),
                name: extra,
                context: None,
                output: None,
            });
        }
    }

    let existing_models = existing_entry
        .as_ref()
        .and_then(|e| e.get("models"))
        .and_then(Value::as_object);
    let final_models: Vec<DiscoveredModel> = if !merged.is_empty() {
        merged
    } else if let Some(em) = existing_models
        && !em.is_empty()
    {
        em.iter()
            .map(|(mid, val)| DiscoveredModel {
                id: mid.clone(),
                name: val
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(mid)
                    .to_owned(),
                context: val
                    .get("limit")
                    .and_then(|l| l.get("context"))
                    .and_then(Value::as_u64),
                output: val
                    .get("limit")
                    .and_then(|l| l.get("output"))
                    .and_then(Value::as_u64),
            })
            .collect()
    } else {
        fallback_models_for_endpoint(&base_url)
    };

    let overrides = read_protocol_overrides(&config_dir);
    let mut models_map = serde_json::Map::new();
    for item in final_models {
        let proto = overrides
            .get(&format!("{target_id}/{}", item.id))
            .copied()
            .unwrap_or_else(|| detect_model_protocol(&item.id, Some(&base_url)));
        let target_url = protocol_base_url(&base_url, proto);
        let modality = detect_model_modality(&item.id);
        let mut entry = json!({
            "name": item.name,
            "settings": {
                "baseURL": target_url,
                "piguProtocol": proto.as_str(),
                "piguModality": modality,
            },
        });
        if (item.context.is_some() || item.output.is_some())
            && let Some(obj) = entry.as_object_mut()
        {
            let ctx = item.context.unwrap_or(200_000);
            let out = item.output.unwrap_or_else(|| ctx.min(32_000));
            obj.insert("limit".to_owned(), json!({ "context": ctx, "output": out }));
        }
        models_map.insert(item.id, entry);
    }

    let mut opts = json!({ "baseURL": base_url });
    if let Some(o) = opts.as_object_mut() {
        if !effective_key.is_empty() {
            o.insert("apiKey".to_owned(), Value::String(effective_key));
        }
        if multimodal_only {
            o.insert("piguMultimodalOnly".to_owned(), Value::Bool(true));
        }
    }

    let provider_entry = if root_key == "providers" {
        json!({
            "package": "@opencode/ai/providers/openai-compatible",
            "name": name,
            "settings": opts,
            "models": Value::Object(models_map),
        })
    } else {
        json!({
            "npm": "@ai-sdk/openai-compatible",
            "name": name,
            "options": opts,
            "models": Value::Object(models_map),
        })
    };

    if let Some(root) = doc.as_object_mut() {
        let container = root.entry(root_key.to_owned()).or_insert_with(|| json!({}));
        if let Some(map) = container.as_object_mut() {
            map.insert(target_id, provider_entry);
        }
    }

    write_pigu_config_doc(&config_dir, &cfg_path, &doc)?;
    state.reload_providers(Some(dir));
    if let Some(engine) = state.engine() {
        engine
            .bus()
            .publish(event_types::INTEGRATION_UPDATED, Some(dir), json!({}));
        engine
            .bus()
            .publish(event_types::CREDENTIAL_UPDATED, Some(dir), json!({}));
    }
    Ok(())
}

fn write_pigu_config_doc(
    cfg_dir: &std::path::Path,
    cfg_path: &std::path::Path,
    doc: &Value,
) -> HandlerResult<()> {
    std::fs::create_dir_all(cfg_dir)
        .map_err(|e| ApiError::unavailable("pigu-config", e.to_string()))?;
    let serialized = serde_json::to_string_pretty(doc)
        .map_err(|e| ApiError::unavailable("pigu-config", e.to_string()))?;
    std::fs::write(cfg_path, format!("{serialized}\n"))
        .map_err(|e| ApiError::unavailable("pigu-config", e.to_string()))?;
    Ok(())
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
    headers: HeaderMap,
    uri: Uri,
) -> HandlerResult<StatusCode> {
    let dir = resolve_dir(&state, &uri, &headers);
    let db = state
        .db()
        .ok_or_else(|| ApiError::unavailable("pigu-db", "Database not available"))?;
    db.activate_credential(&credential_id)?;
    state.reload_providers(Some(&dir));
    if let Some(engine) = state.engine() {
        engine
            .bus()
            .publish(event_types::CREDENTIAL_UPDATED, Some(&dir), json!({}));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/credential/{credential_id}`
pub async fn credential_remove(
    State(state): State<PiguServerState>,
    AxumPath(credential_id): AxumPath<String>,
    headers: HeaderMap,
    uri: Uri,
) -> HandlerResult<StatusCode> {
    let dir = resolve_dir(&state, &uri, &headers);
    let db = state
        .db()
        .ok_or_else(|| ApiError::unavailable("pigu-db", "Database not available"))?;
    db.delete_credential(&credential_id)?;
    state.reload_providers(Some(&dir));
    if let Some(engine) = state.engine() {
        engine
            .bus()
            .publish(event_types::INTEGRATION_UPDATED, Some(&dir), json!({}));
        engine
            .bus()
            .publish(event_types::CREDENTIAL_UPDATED, Some(&dir), json!({}));
    }
    Ok(StatusCode::NO_CONTENT)
}

// ============================================================================
// 4. Session Diff, Command, Skill, and Move
// ============================================================================

/// Query params for `GET /api/session/{session_id}/diff`.
#[derive(Debug, Default, Deserialize)]
pub struct SessionDiffQuery {
    /// Optional user message ID whose turn to diff (defaults to newest turn).
    #[serde(default)]
    pub from: Option<String>,
    /// Optional later user message ID extending the diff range through that turn.
    #[serde(default)]
    pub to: Option<String>,
    /// Optional hunk context lines (omit for full-file patches).
    #[serde(default)]
    pub context: Option<u32>,
}

/// `GET /api/session/{session_id}/diff`: computes per-turn snapshot diffs (falling back to
/// workspace Git diffs when no snapshots exist and no explicit turn boundary was requested).
pub async fn session_diff(
    State(state): State<PiguServerState>,
    AxumPath(session_id): AxumPath<String>,
    Query(query): Query<SessionDiffQuery>,
) -> HandlerResult<impl IntoResponse> {
    let engine = state
        .engine()
        .ok_or_else(|| ApiError::unavailable("pigu-core", "SessionEngine unavailable"))?;
    if let Some(turn_diffs) = engine
        .session_diff(
            &session_id,
            query.from.as_deref(),
            query.to.as_deref(),
            query.context,
        )
        .await?
    {
        return Ok(Json(json!({ "data": turn_diffs })));
    }
    let session = engine.get_session(&session_id).await?;
    let dir = std::path::PathBuf::from(session.location.directory);
    let context = query.context;
    let diffs = tokio::task::spawn_blocking(move || {
        vcs_diff(
            &dir,
            pigu_schema::vcs::VcsMode::Working,
            &DiffOptions {
                context,
                ..DiffOptions::default()
            },
        )
        .unwrap_or_default()
    })
    .await
    .unwrap_or_default();
    Ok(Json(json!({ "data": diffs })))
}

/// Request body for `POST /api/session/{session_id}/command`.
///
/// Accepts the canonical Protocol shape (`{ name, text, delivery, files, agents, skills }`)
/// as well as legacy aliases (`command`, `arguments`).
#[derive(Debug, Deserialize)]
pub struct SessionCommandPayload {
    /// Slash command name (without leading `/`).
    #[serde(alias = "command")]
    pub name: String,
    /// Optional command arguments / trailing user input.
    #[serde(default, alias = "arguments")]
    pub text: Option<String>,
    /// Optional inbox delivery mode (`steer` default).
    #[serde(default)]
    pub delivery: InboxDelivery,
    /// Optional file attachments forwarded from composer.
    #[serde(default)]
    pub files: Vec<pigu_schema::session::PromptFileAttachment>,
    /// Optional skill attachments forwarded from composer.
    #[serde(default)]
    pub skills: Vec<pigu_schema::session::PromptSkillAttachment>,
}

fn format_native_slash(cmd: &str, args: &str) -> String {
    if args.is_empty() {
        format!("/{cmd}")
    } else {
        format!("/{cmd} {args}")
    }
}

fn expand_universal_command_prompt(cmd: &str, args: &str, workspace_dir: &str) -> String {
    match cmd {
        "init" => {
            let focus = if args.is_empty() {
                String::new()
            } else {
                format!("\n\nUser-provided focus or constraints:\n{args}")
            };
            format!(
                "Create or update `AGENTS.md` in `{workspace_dir}`.\n\
                 Inspect the repository's manifests, build/lint/test scripts, CI workflows, and existing instruction files (`AGENTS.md`, `CLAUDE.md`, `.cursor/rules`).\n\
                 Produce a concise, high-signal guide covering exact developer commands, package boundaries, architecture conventions, and non-obvious constraints.{focus}"
            )
        }
        "review" => {
            let target = if args.is_empty() {
                "Review all uncommitted changes (`git status --short`, `git diff`, and `git diff --cached`).".to_owned()
            } else {
                format!("Review the target specified by the user: `{args}` (commit hash, branch diff, or PR).")
            };
            format!(
                "Act as a rigorous code reviewer for workspace `{workspace_dir}`.\n\
                 {target}\n\
                 Read surrounding file context beyond the raw diff and report only verified, high-signal bugs, regressions, edge cases, security issues, and missing tests with exact file/line references."
            )
        }
        "plan" => {
            let task = if args.is_empty() {
                "the current task in this conversation"
            } else {
                args
            };
            format!(
                "Enter planning mode for: {task}\n\
                 Inspect the relevant codebase first without modifying files, then present a concise, concrete step-by-step implementation and verification plan for user approval before editing code."
            )
        }
        "goal" => {
            let objective = if args.is_empty() {
                "Complete the current objective thoroughly."
            } else {
                args
            };
            format!(
                "Goal mode: {objective}\n\
                 Break the goal into clear verifiable milestones, execute each step thoroughly, verify every change with real commands/tests, and do not stop until the goal is fully achieved or a hard external blocker is reached."
            )
        }
        "help" => {
            "Summarize Pigu's available slash commands (`/compact`, `/review`, `/init`, `/plan`, `/goal`, `/new`, `/undo`, `/redo`, `/fork`, `/model`, `/agent`, `/reload`, plus active engine native commands and `/<skill>`), `@` context mentions, and workflow tips concisely in the user's language.".to_owned()
        }
        _ => format_native_slash(cmd, args),
    }
}

/// `POST /api/session/{session_id}/command`: executes a slash command on the session.
pub async fn session_command(
    State(state): State<PiguServerState>,
    AxumPath(session_id): AxumPath<String>,
    Json(payload): Json<SessionCommandPayload>,
) -> HandlerResult<StatusCode> {
    let engine = state
        .engine()
        .ok_or_else(|| ApiError::unavailable("pigu-core", "SessionEngine unavailable"))?;
    let cmd = payload
        .name
        .trim()
        .trim_start_matches('/')
        .to_ascii_lowercase();
    let args = payload.text.as_deref().unwrap_or_default().trim();
    if cmd == "compact" {
        let _ = engine
            .compact(
                &session_id,
                pigu_schema::session::SessionCompactInput {
                    id: None,
                    delivery: payload.delivery,
                },
            )
            .await?;
        return Ok(StatusCode::NO_CONTENT);
    }

    let session = engine.get_session(&session_id).await?;
    let raw_name = payload.name.trim().trim_start_matches('/');
    let prompt_text = if matches!(cmd.as_str(), "init" | "review" | "plan" | "goal") {
        if engine.supports_native_slash_command(&session, &cmd) {
            format_native_slash(&cmd, args)
        } else {
            expand_universal_command_prompt(&cmd, args, &session.location.directory)
        }
    } else if cmd == "help" {
        expand_universal_command_prompt("help", args, &session.location.directory)
    } else if matches!(
        engine.native_engine_for_session(&session),
        Some(ExternalSourceApp::Agy | ExternalSourceApp::Claude)
    ) {
        // Antigravity and Claude Code expand vendor slash commands (`/boost`, `/grill-me`,
        // `/security-review`) and installed `/<skill>` prompts natively.
        format_native_slash(raw_name, args)
    } else {
        // For cloud API providers and other CLI engines (e.g. Codex, PiguToken `gpt-6.2-sol`),
        // resolve matching installed skills from `SkillRegistry` and inline their instructions.
        let dir = std::path::PathBuf::from(&session.location.directory);
        let cfg = state.skill_config().clone();
        let needle = raw_name.to_owned();
        let matched_skill = tokio::task::spawn_blocking(move || {
            discover_skills(&dir, &cfg).ok().and_then(|skills| {
                skills.into_iter().find(|s| {
                    s.id.eq_ignore_ascii_case(&needle) || s.name.eq_ignore_ascii_case(&needle)
                })
            })
        })
        .await
        .ok()
        .flatten();
        if let Some(skill) = matched_skill {
            let body = skill.content.trim();
            if args.is_empty() {
                format!(
                    "<skill name=\"{}\" path=\"{}\">\n{body}\n</skill>\n\nFollow the `{}` skill instructions for this workspace.",
                    skill.id, skill.path, skill.id
                )
            } else {
                format!(
                    "<skill name=\"{}\" path=\"{}\">\n{body}\n</skill>\n\n{args}",
                    skill.id, skill.path
                )
            }
        } else {
            format_native_slash(raw_name, args)
        }
    };

    let _ = engine
        .prompt(
            &session_id,
            SessionPromptInput {
                text: prompt_text,
                files: payload.files,
                skills: payload.skills,
                delivery: payload.delivery,
                resume: true,
                ..SessionPromptInput::default()
            },
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Request body for `POST /api/experimental/session/{session_id}/skill`.
#[derive(Debug, Deserialize)]
pub struct SessionSkillPayload {
    /// Skill name / ID.
    #[serde(alias = "id")]
    pub name: String,
    /// Optional user prompt accompanying the skill.
    #[serde(default)]
    pub arguments: Option<String>,
    /// Optional resume flag (defaults to `true`).
    #[serde(default = "default_resume_true")]
    pub resume: bool,
}

fn default_resume_true() -> bool {
    true
}

/// `POST /api/experimental/session/{session_id}/skill`: invokes a skill inside the session,
/// expanding its `SKILL.md` instructions when discovered on disk.
pub async fn session_skill(
    State(state): State<PiguServerState>,
    AxumPath(session_id): AxumPath<String>,
    Json(payload): Json<SessionSkillPayload>,
) -> HandlerResult<impl IntoResponse> {
    let engine = state
        .engine()
        .ok_or_else(|| ApiError::unavailable("pigu-core", "SessionEngine unavailable"))?;
    let session = engine.get_session(&session_id).await?;
    let dir = std::path::PathBuf::from(&session.location.directory);
    let cfg = state.skill_config().clone();
    let needle = payload.name.trim().to_owned();
    let matched_skill = tokio::task::spawn_blocking(move || {
        discover_skills(&dir, &cfg).ok().and_then(|skills| {
            skills.into_iter().find(|s| {
                s.id.eq_ignore_ascii_case(&needle) || s.name.eq_ignore_ascii_case(&needle)
            })
        })
    })
    .await
    .ok()
    .flatten();

    let args = payload.arguments.as_deref().map_or("", str::trim);
    let prompt_text = if let Some(skill) = matched_skill {
        let body = skill.content.trim();
        if args.is_empty() {
            format!(
                "<skill name=\"{}\" path=\"{}\">\n{body}\n</skill>\n\nFollow the `{}` skill instructions for this workspace.",
                skill.id, skill.path, skill.id
            )
        } else {
            format!(
                "<skill name=\"{}\" path=\"{}\">\n{body}\n</skill>\n\n{args}",
                skill.id, skill.path
            )
        }
    } else if !args.is_empty() {
        format!("Use skill `{}`: {args}", payload.name.trim())
    } else {
        format!("Use skill `{}`.", payload.name.trim())
    };

    let _ = engine
        .prompt(
            &session_id,
            SessionPromptInput {
                text: prompt_text,
                delivery: InboxDelivery::Steer,
                resume: payload.resume,
                ..SessionPromptInput::default()
            },
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Request body for `POST /api/session/{session_id}/move`.
///
/// Accepts both the canonical Protocol payload `{ directory, delivery? }` and legacy `{ location: { directory } }`.
#[derive(Debug, Deserialize)]
pub struct SessionMovePayload {
    /// Target workspace directory (canonical Protocol shape).
    #[serde(default)]
    pub directory: Option<String>,
    /// Optional legacy wrapped location object.
    #[serde(default)]
    pub location: Option<pigu_schema::api::LocationRef>,
    /// Optional delivery mode.
    #[serde(default)]
    pub delivery: Option<InboxDelivery>,
}

/// `POST /api/session/{session_id}/move`: moves the session to a new directory, persists a
/// `location-switched` message, and emits `session.moved`.
pub async fn session_move(
    State(state): State<PiguServerState>,
    AxumPath(session_id): AxumPath<String>,
    Json(payload): Json<SessionMovePayload>,
) -> HandlerResult<StatusCode> {
    let target = payload
        .directory
        .as_deref()
        .or_else(|| payload.location.as_ref().map(|l| l.directory.as_str()))
        .map(str::trim)
        .unwrap_or_default();
    if target.is_empty() {
        return Err(ApiError::invalid_request(
            "directory is required",
            Some("directory"),
        ));
    }
    if let Some(engine) = state.engine() {
        let _ = engine.move_session(&session_id, target).await?;
    } else {
        let db = state
            .db()
            .ok_or_else(|| ApiError::unavailable("pigu-db", "Database not available"))?;
        let _ = db.move_session_directory(&session_id, target)?;
    }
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
