//! Full-duplex stdio JSON-RPC 2.0 server (`pigu rpc`) for zero-port cross-language SDK integration.
//!
//! Reads one JSON-RPC request per line from stdin, dispatches each request concurrently so
//! long-running operations (`session.wait`) never block callbacks (`tool.reply`, `permission.reply`),
//! and writes newline-delimited JSON-RPC responses and `event` notifications to stdout.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use anyhow::Result;
use pigu_core::{SessionEngine, SessionEngineConfig};
use pigu_db::{OpenOptions, PiguDb, PiguPaths, SessionListFilter};
use pigu_providers::ProviderRegistry;
use pigu_pty::fs::{
    list_directory, resolve_confined_file, resolve_location_root, write_file as fs_write_file,
};
use pigu_pty::git::{DiffOptions, vcs_branches, vcs_diff, vcs_status};
use pigu_pty::skill::{SkillDiscoveryConfig, discover_skills};
use pigu_schema::fs::FsFindInput;
use pigu_schema::mcp::McpServerConfig;
use pigu_schema::memory::{
    MemoryRemoveInput, MemorySnapshotInput, MemoryToggleInput, MemoryUpsertInput,
};
use pigu_schema::permission::PermissionReplyDecision;
use pigu_schema::provider::ModelRef;
use pigu_schema::sdk::{AgentUpsertInput, SdkProviderConfigInput, SdkToolCallReply, SdkToolSpec};
use pigu_schema::session::{
    SessionCompactInput, SessionCreateInput, SessionPromptInput, SessionRevertStageInput,
    SessionUpdateInput, ToolProfile,
};
use pigu_schema::vcs::VcsMode;
use pigu_swarm::{RemoteServerRegistry, SubagentManager, SwarmManager};
use pigu_tools::{McpManager, TodoStore, ToolContext};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Launch parameters for `pigu rpc`.
pub(crate) struct RpcLaunchArgs {
    pub dir: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub config_dir: Option<PathBuf>,
    pub auto_approve: bool,
    pub tool_profile: ToolProfile,
    pub namespace: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct RpcPaths {
    pub workspace: PathBuf,
    pub config_dir: PathBuf,
    pub home_dir: PathBuf,
}

#[derive(Debug, Clone, Default)]
struct EventSubscription {
    enabled: bool,
    types: Option<HashSet<String>>,
    session_id: Option<String>,
}

/// Starts the stdio JSON-RPC server against resolved workspace/data paths.
pub(crate) async fn run_rpc(args: RpcLaunchArgs) -> Result<()> {
    let mut paths = PiguPaths::resolve();
    if let Some(custom_data) = args.data_dir {
        paths.data_dir.clone_from(&custom_data);
        paths.db_path = custom_data.join("pigu.db");
        paths.legacy_db_path = None;
    }
    if let Some(custom_config) = args.config_dir {
        paths.config_dir = custom_config;
    }
    let workspace = match args.dir {
        Some(d) => d,
        None => std::env::current_dir()?,
    };

    let db = PiguDb::open(&OpenOptions::with_legacy_migration(
        paths.db_path.clone(),
        paths.legacy_db_path.clone(),
    ))?;
    let providers = ProviderRegistry::load(&paths.home_dir, &paths.config_dir);
    let engine = SessionEngine::new(
        SessionEngineConfig {
            default_directory: workspace.clone(),
            home_dir: paths.home_dir.clone(),
            config_dir: paths.config_dir.clone(),
            memory_data_dir: paths.data_dir.clone(),
            auto_approve_permissions: args.auto_approve,
            ..SessionEngineConfig::default()
        },
        db,
        providers,
        McpManager::new(),
    );
    engine.set_default_tool_profile(args.tool_profile);
    engine.set_default_namespace(args.namespace.as_deref());

    let remotes = RemoteServerRegistry::new();
    let subagents = SubagentManager::new(
        engine.clone(),
        remotes.clone(),
        paths.config_dir.clone(),
        paths.home_dir.clone(),
    );
    let swarms = SwarmManager::new(engine.clone(), remotes, paths.data_dir);
    for tool in subagents.tools() {
        engine.tools().register_tool(tool);
    }
    for tool in swarms.tools() {
        engine.tools().register_tool(tool);
    }

    let rpc_paths = RpcPaths {
        workspace,
        config_dir: paths.config_dir,
        home_dir: paths.home_dir,
    };
    let stdin = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    serve_rpc_io(engine, rpc_paths, stdin, stdout).await
}

/// Drives the full-duplex JSON-RPC 2.0 loop over arbitrary async reader/writer streams.
pub(crate) async fn serve_rpc_io<R, W>(
    engine: SessionEngine,
    rpc_paths: RpcPaths,
    mut reader: R,
    mut writer: W,
) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (out_tx, mut out_rx) = mpsc::channel::<String>(256);
    let writer_task = tokio::spawn(async move {
        while let Some(line) = out_rx.recv().await {
            if writer.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if writer.write_all(b"\n").await.is_err() {
                break;
            }
            if writer.flush().await.is_err() {
                break;
            }
        }
    });

    let sub_state = Arc::new(RwLock::new(EventSubscription::default()));
    let mut bus_rx = engine.bus().subscribe();
    let sub_for_events = Arc::clone(&sub_state);
    let tx_for_events = out_tx.clone();
    let event_task = tokio::spawn(async move {
        loop {
            match bus_rx.recv().await {
                Ok(ev) => {
                    let should_send = sub_for_events.read().is_ok_and(|sub| {
                        if !sub.enabled {
                            return false;
                        }
                        if let Some(types) = &sub.types
                            && !types.is_empty()
                            && !types.contains(&ev.event_type)
                        {
                            return false;
                        }
                        if let Some(sid) = &sub.session_id
                            && ev.data.get("sessionID").and_then(Value::as_str)
                                != Some(sid.as_str())
                        {
                            return false;
                        }
                        true
                    });
                    if !should_send {
                        continue;
                    }
                    let frame = json!({
                        "jsonrpc": "2.0",
                        "method": "event",
                        "params": ev,
                    });
                    if tx_for_events.send(frame.to_string()).await.is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                let err_resp = rpc_error(&Value::Null, -32_700, &format!("Parse error: {err}"));
                let _ = out_tx.send(err_resp.to_string()).await;
                continue;
            }
        };

        let id = parsed.get("id").cloned();
        let Some(method) = parsed
            .get("method")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
        else {
            if let Some(req_id) = id {
                let _ = out_tx
                    .send(rpc_error(&req_id, -32_600, "Missing `method`").to_string())
                    .await;
            }
            continue;
        };
        let params = parsed
            .get("params")
            .cloned()
            .unwrap_or_else(|| Value::Object(serde_json::Map::new()));

        if method == "shutdown" {
            if let Some(req_id) = id {
                let _ = out_tx
                    .send(rpc_result(&req_id, &json!({ "ok": true })).to_string())
                    .await;
            }
            break;
        }

        let eng = engine.clone();
        let paths_clone = rpc_paths.clone();
        let sub = Arc::clone(&sub_state);
        let tx = out_tx.clone();
        tokio::spawn(async move {
            let outcome = dispatch_rpc(&eng, &paths_clone, &sub, &method, params).await;
            if let Some(req_id) = id {
                let frame = match outcome {
                    Ok(val) => rpc_result(&req_id, &val),
                    Err((code, msg)) => rpc_error(&req_id, code, &msg),
                };
                let _ = tx.send(frame.to_string()).await;
            }
        });
    }

    event_task.abort();
    engine.shutdown().await;
    drop(out_tx);
    let _ = writer_task.await;
    Ok(())
}

async fn dispatch_rpc(
    engine: &SessionEngine,
    rpc_paths: &RpcPaths,
    sub_state: &Arc<RwLock<EventSubscription>>,
    method: &str,
    params: Value,
) -> std::result::Result<Value, (i32, String)> {
    let workspace: &Path = &rpc_paths.workspace;
    match method {
        "initialize" => Ok(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "directory": workspace.display().to_string(),
            "defaultModel": engine.providers().default_model(),
            "toolProfile": engine.default_tool_profile().as_str(),
            "namespace": engine.default_namespace(),
            "capabilities": {
                "streamingEvents": true,
                "customAgents": true,
                "callbackTools": true,
                "permissions": true,
                "forms": true,
                "providers": true,
                "config": true,
                "memory": true,
                "skills": true,
                "mcp": true,
                "websearch": true,
                "fs": engine.default_tool_profile() == ToolProfile::Full,
                "vcs": engine.default_tool_profile() == ToolProfile::Full,
                "responseFormat": true,
                "namespaces": true,
            }
        })),
        "ping" => Ok(json!({ "ok": true })),
        "provider.list" => Ok(json!({ "providers": engine.providers().list_providers() })),
        "provider.configure" => {
            let input: SdkProviderConfigInput = serde_json::from_value(params)
                .map_err(|e| (-32_602, format!("Invalid provider config: {e}")))?;
            let info = engine
                .providers()
                .configure_cloud_provider(&input, &rpc_paths.config_dir)
                .map_err(|e| (-32_000, e.to_string()))?;
            Ok(json!({ "provider": info }))
        }
        "provider.remove" => {
            let id = req_str(&params, "id")?;
            let removed = engine.providers().remove_provider(id);
            Ok(json!({ "removed": removed }))
        }
        "config.get" => {
            let cfg_path = rpc_paths.config_dir.join("pigu.json");
            let doc = std::fs::read_to_string(&cfg_path)
                .ok()
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .unwrap_or_else(|| json!({}));
            Ok(json!({ "path": cfg_path.display().to_string(), "config": doc }))
        }
        "config.update" => {
            let patch = params.get("patch").cloned().unwrap_or(params);
            let Some(updates) = patch.as_object() else {
                return Err((-32_602, "Config patch must be a JSON object".to_owned()));
            };
            let cfg_path = rpc_paths.config_dir.join("pigu.json");
            let mut doc = std::fs::read_to_string(&cfg_path)
                .ok()
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({}));
            if let Some(target) = doc.as_object_mut() {
                for (k, v) in updates {
                    if v.is_null() {
                        target.remove(k);
                    } else {
                        target.insert(k.clone(), v.clone());
                    }
                }
            }
            std::fs::create_dir_all(&rpc_paths.config_dir).map_err(|e| (-32_000, e.to_string()))?;
            let serialized =
                serde_json::to_string_pretty(&doc).map_err(|e| (-32_000, e.to_string()))?;
            std::fs::write(&cfg_path, format!("{serialized}\n"))
                .map_err(|e| (-32_000, e.to_string()))?;
            engine
                .providers()
                .reload(&rpc_paths.home_dir, &rpc_paths.config_dir);
            Ok(json!({ "ok": true, "config": doc }))
        }
        "model.list" => {
            let types: Option<Vec<String>> =
                params.get("types").and_then(Value::as_array).map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToOwned::to_owned)
                        .collect()
                });
            Ok(json!({ "models": engine.providers().list_models(types.as_deref()) }))
        }
        "model.default" => Ok(json!({ "model": engine.providers().default_model() })),
        "agent.list" => Ok(json!({ "agents": engine.agents().list() })),
        "agent.get" => {
            let id = req_str(&params, "id")?;
            let agent = engine
                .agents()
                .get(id)
                .ok_or_else(|| (-32_004, format!("Agent not found: {id}")))?;
            Ok(json!({ "agent": agent }))
        }
        "agent.register" => {
            let input: AgentUpsertInput = serde_json::from_value(params)
                .map_err(|e| (-32_602, format!("Invalid agent input: {e}")))?;
            let agent = engine.register_agent(input).map_err(|e| map_core_err(&e))?;
            Ok(json!({ "agent": agent }))
        }
        "agent.remove" => {
            let id = req_str(&params, "id")?;
            engine.remove_agent(id).map_err(|e| map_core_err(&e))?;
            Ok(json!({ "ok": true }))
        }
        "tool.list" => Ok(json!({ "tools": engine.sdk_tools().list() })),
        "tool.register" => {
            let spec: SdkToolSpec = serde_json::from_value(params)
                .map_err(|e| (-32_602, format!("Invalid tool spec: {e}")))?;
            let tool = engine
                .sdk_tools()
                .register(spec)
                .map_err(|e| map_core_err(&e))?;
            Ok(json!({ "tool": tool }))
        }
        "tool.unregister" => {
            let name = req_str(&params, "name")?;
            engine
                .sdk_tools()
                .unregister(name)
                .await
                .map_err(|e| map_core_err(&e))?;
            Ok(json!({ "ok": true }))
        }
        "tool.unregister_owner" => {
            let owner_id = req_str(&params, "ownerID")?;
            let removed = engine.sdk_tools().unregister_owner(owner_id).await;
            Ok(json!({ "removed": removed }))
        }
        "tool.calls" => {
            let owner_id = params.get("ownerID").and_then(Value::as_str);
            let session_id = params.get("sessionID").and_then(Value::as_str);
            let calls = engine
                .sdk_tools()
                .list_pending_calls(owner_id, session_id)
                .await;
            Ok(json!({ "calls": calls }))
        }
        "tool.reply" => {
            let call_id = req_str(&params, "callID")?.to_owned();
            let reply: SdkToolCallReply = serde_json::from_value(params)
                .map_err(|e| (-32_602, format!("Invalid tool reply: {e}")))?;
            engine
                .sdk_tools()
                .reply(&call_id, reply)
                .await
                .map_err(|e| map_core_err(&e))?;
            Ok(json!({ "ok": true }))
        }
        "session.create" => {
            let input: SessionCreateInput = serde_json::from_value(params)
                .map_err(|e| (-32_602, format!("Invalid session create input: {e}")))?;
            let session = engine
                .create_session(&input)
                .await
                .map_err(|e| map_core_err(&e))?;
            Ok(json!({ "session": session }))
        }
        "session.get" => {
            let sid = req_str(&params, "sessionID")?;
            let session = engine
                .get_session(sid)
                .await
                .map_err(|e| map_core_err(&e))?;
            Ok(json!({ "session": session }))
        }
        "session.list" => {
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or(100)
                .clamp(1, 5_000);
            let offset = params
                .get("offset")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or(0);
            let search = params
                .get("search")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let archived = params.get("archived").and_then(Value::as_bool);
            let directory = params
                .get("directory")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let namespace = params
                .get("namespace")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .or_else(|| engine.default_namespace());
            let ascending = params
                .get("order")
                .and_then(Value::as_str)
                .is_some_and(|v| v.eq_ignore_ascii_case("asc"));
            let (sessions, has_more) = engine
                .list_sessions(&SessionListFilter {
                    project_id: None,
                    namespace,
                    parent_id: None,
                    directory,
                    roots_only: params
                        .get("roots")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    search,
                    archived,
                    ascending,
                    limit,
                    offset,
                })
                .await
                .map_err(|e| map_core_err(&e))?;
            Ok(json!({ "sessions": sessions, "hasMore": has_more }))
        }
        "session.update" => {
            let sid = req_str(&params, "sessionID")?.to_owned();
            let patch: SessionUpdateInput = serde_json::from_value(params)
                .map_err(|e| (-32_602, format!("Invalid session update input: {e}")))?;
            let session = engine
                .update_session(&sid, &patch)
                .await
                .map_err(|e| map_core_err(&e))?;
            Ok(json!({ "session": session }))
        }
        "session.delete" => {
            let sid = req_str(&params, "sessionID")?;
            engine
                .remove_session(sid)
                .await
                .map_err(|e| map_core_err(&e))?;
            Ok(json!({ "ok": true }))
        }
        "session.messages" => {
            let sid = req_str(&params, "sessionID")?;
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or(200)
                .clamp(1, 5_000);
            let offset = params
                .get("offset")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or(0);
            let (messages, has_more) = engine
                .list_messages(sid, limit, offset, false)
                .await
                .map_err(|e| map_core_err(&e))?;
            Ok(json!({ "messages": messages, "hasMore": has_more }))
        }
        "session.prompt" => {
            let sid = req_str(&params, "sessionID")?.to_owned();
            let input: SessionPromptInput = serde_json::from_value(params)
                .map_err(|e| (-32_602, format!("Invalid prompt input: {e}")))?;
            let item_id = engine
                .prompt(&sid, input)
                .await
                .map_err(|e| map_core_err(&e))?;
            Ok(json!({ "id": item_id, "sessionID": sid }))
        }
        "session.wait" => {
            let sid = req_str(&params, "sessionID")?;
            engine.wait(sid).await.map_err(|e| map_core_err(&e))?;
            Ok(json!({ "ok": true }))
        }
        "session.interrupt" => {
            let sid = req_str(&params, "sessionID")?;
            engine.interrupt(sid).await.map_err(|e| map_core_err(&e))?;
            Ok(json!({ "ok": true }))
        }
        "session.compact" => {
            let sid = req_str(&params, "sessionID")?.to_owned();
            let input: SessionCompactInput = serde_json::from_value(params)
                .map_err(|e| (-32_602, format!("Invalid compact input: {e}")))?;
            let item_id = engine
                .compact(&sid, input)
                .await
                .map_err(|e| map_core_err(&e))?;
            Ok(json!({ "id": item_id }))
        }
        "session.switch_agent" => {
            let sid = req_str(&params, "sessionID")?;
            let agent = req_str(&params, "agent")?;
            engine
                .switch_agent(sid, agent)
                .await
                .map_err(|e| map_core_err(&e))?;
            Ok(json!({ "ok": true }))
        }
        "session.switch_model" => {
            let sid = req_str(&params, "sessionID")?;
            let model_val = params
                .get("model")
                .cloned()
                .ok_or_else(|| (-32_602, "Missing `model`".to_owned()))?;
            let model: ModelRef = serde_json::from_value(model_val)
                .map_err(|e| (-32_602, format!("Invalid `model`: {e}")))?;
            engine
                .switch_model(sid, &model)
                .await
                .map_err(|e| map_core_err(&e))?;
            Ok(json!({ "ok": true }))
        }
        "session.diff" => {
            let sid = req_str(&params, "sessionID")?;
            let from = params.get("from").and_then(Value::as_str);
            let to = params.get("to").and_then(Value::as_str);
            let files = engine
                .session_diff(sid, from, to, None)
                .await
                .map_err(|e| map_core_err(&e))?
                .unwrap_or_default();
            Ok(json!({ "files": files }))
        }
        "session.fork" => {
            let sid = req_str(&params, "sessionID")?;
            let before = params.get("before").and_then(Value::as_str);
            let forked = engine
                .fork_session(sid, before)
                .await
                .map_err(|e| map_core_err(&e))?;
            Ok(json!({ "session": forked }))
        }
        "session.revert_stage" => {
            let sid = req_str(&params, "sessionID")?.to_owned();
            let message_id = req_str(&params, "messageID")?.to_owned();
            let files = params.get("files").and_then(Value::as_bool);
            let revert = engine
                .revert_stage(&sid, SessionRevertStageInput { message_id, files })
                .await
                .map_err(|e| map_core_err(&e))?;
            Ok(json!({ "revert": revert }))
        }
        "session.revert_clear" => {
            let sid = req_str(&params, "sessionID")?;
            engine
                .revert_clear(sid)
                .await
                .map_err(|e| map_core_err(&e))?;
            Ok(json!({ "ok": true }))
        }
        "session.revert_commit" => {
            let sid = req_str(&params, "sessionID")?;
            engine
                .revert_commit(sid)
                .await
                .map_err(|e| map_core_err(&e))?;
            Ok(json!({ "ok": true }))
        }
        "session.generate" => {
            let sid = req_str(&params, "sessionID")?;
            let prompt = req_str(&params, "prompt")?;
            let system = params.get("system").and_then(Value::as_str);
            let text = engine
                .generate_transient(sid, prompt, system, None, CancellationToken::new())
                .await
                .map_err(|e| map_core_err(&e))?;
            Ok(json!({ "text": text }))
        }
        "session.move" => {
            let sid = req_str(&params, "sessionID")?;
            let directory = req_str(&params, "directory")?;
            let moved = engine
                .move_session(sid, directory)
                .await
                .map_err(|e| map_core_err(&e))?;
            Ok(json!({ "session": moved }))
        }
        "memory.snapshot" => {
            let input: MemorySnapshotInput = serde_json::from_value(params).unwrap_or_default();
            let ns = input
                .namespace
                .clone()
                .or_else(|| engine.default_namespace());
            let store = engine.memory().resolve_store(ns.as_deref());
            let loc_dir = workspace.display().to_string();
            let snap = tokio::task::spawn_blocking(move || store.snapshot(&loc_dir, &input))
                .await
                .map_err(|e| (-32_000, e.to_string()))?
                .map_err(|e| (-32_000, e.to_string()))?;
            serde_json::to_value(&snap).map_err(|e| (-32_000, e.to_string()))
        }
        "memory.upsert" => {
            let input: MemoryUpsertInput = serde_json::from_value(params)
                .map_err(|e| (-32_602, format!("Invalid memory upsert input: {e}")))?;
            let ns = input
                .namespace
                .clone()
                .or_else(|| engine.default_namespace());
            let store = engine.memory().resolve_store(ns.as_deref());
            let loc_dir = workspace.display().to_string();
            let item = tokio::task::spawn_blocking(move || store.upsert(&loc_dir, &input))
                .await
                .map_err(|e| (-32_000, e.to_string()))?
                .map_err(|e| (-32_000, e.to_string()))?;
            serde_json::to_value(&item).map_err(|e| (-32_000, e.to_string()))
        }
        "memory.toggle" => {
            let input: MemoryToggleInput = serde_json::from_value(params)
                .map_err(|e| (-32_602, format!("Invalid memory toggle input: {e}")))?;
            let ns = input
                .namespace
                .clone()
                .or_else(|| engine.default_namespace());
            let store = engine.memory().resolve_store(ns.as_deref());
            let item = tokio::task::spawn_blocking(move || store.toggle(&input))
                .await
                .map_err(|e| (-32_000, e.to_string()))?
                .map_err(|e| (-32_000, e.to_string()))?;
            serde_json::to_value(&item).map_err(|e| (-32_000, e.to_string()))
        }
        "memory.remove" => {
            let input: MemoryRemoveInput = serde_json::from_value(params)
                .map_err(|e| (-32_602, format!("Invalid memory remove input: {e}")))?;
            let ns = input
                .namespace
                .clone()
                .or_else(|| engine.default_namespace());
            let store = engine.memory().resolve_store(ns.as_deref());
            let removed = tokio::task::spawn_blocking(move || store.remove(&input.id))
                .await
                .map_err(|e| (-32_000, e.to_string()))?
                .map_err(|e| (-32_000, e.to_string()))?;
            Ok(json!({ "removed": removed }))
        }
        "skill.list" => {
            let target_dir = params
                .get("directory")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map_or_else(|| workspace.to_path_buf(), PathBuf::from);
            let cfg = SkillDiscoveryConfig {
                home_dir: rpc_paths.home_dir.clone(),
                config_dir: rpc_paths.config_dir.clone(),
            };
            let skills = tokio::task::spawn_blocking(move || discover_skills(&target_dir, &cfg))
                .await
                .map_err(|e| (-32_000, e.to_string()))?
                .map_err(|e| (-32_000, e.to_string()))?;
            Ok(json!({ "skills": skills }))
        }
        "mcp.list" => {
            let servers = engine.mcp().list_servers().await;
            Ok(json!({ "servers": servers }))
        }
        "mcp.add" => {
            let name = req_str(&params, "name")?.to_owned();
            let config_val = params
                .get("config")
                .cloned()
                .ok_or_else(|| (-32_602, "Missing `config`".to_owned()))?;
            let cfg: McpServerConfig = serde_json::from_value(config_val)
                .map_err(|e| (-32_602, format!("Invalid MCP config: {e}")))?;
            engine
                .mcp()
                .add_server(name.clone(), cfg)
                .await
                .map_err(|e| (-32_000, e.to_string()))?;
            Ok(json!({ "ok": true, "name": name }))
        }
        "mcp.remove" => {
            let name = req_str(&params, "name")?;
            engine
                .mcp()
                .remove_server(name)
                .await
                .map_err(|e| (-32_000, e.to_string()))?;
            Ok(json!({ "ok": true }))
        }
        "mcp.connect" => {
            let name = req_str(&params, "name")?;
            engine
                .mcp()
                .connect(name)
                .await
                .map_err(|e| (-32_000, e.to_string()))?;
            Ok(json!({ "ok": true }))
        }
        "mcp.disconnect" => {
            let name = req_str(&params, "name")?;
            engine
                .mcp()
                .disconnect(name)
                .await
                .map_err(|e| (-32_000, e.to_string()))?;
            Ok(json!({ "ok": true }))
        }
        "mcp.resources" => {
            let resources = engine.mcp().resource_catalog().await;
            let templates = engine.mcp().resource_template_catalog().await;
            Ok(json!({ "resources": resources, "templates": templates }))
        }
        "websearch.providers" => Ok(json!({
            "providers": [{
                "id": "duckduckgo",
                "name": "DuckDuckGo",
                "available": true,
            }]
        })),
        "websearch.search" => {
            let query = req_str(&params, "query")?.to_owned();
            let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(8);
            let ctx = ToolContext {
                session_id: "rpc_websearch".to_owned(),
                project_id: "rpc".to_owned(),
                cwd: workspace.to_path_buf(),
                is_top_level_session: true,
                home_dir: rpc_paths.home_dir.clone(),
                memory: engine.memory().clone(),
                skill_config: SkillDiscoveryConfig {
                    home_dir: rpc_paths.home_dir.clone(),
                    config_dir: rpc_paths.config_dir.clone(),
                },
                todos: TodoStore::new(),
                http_client: engine.providers().http_client().clone(),
                permission_checker: None,
                form_prompter: None,
                session_metadata: None,
                turn_metadata: None,
                extensions: Arc::new(pigu_tools::ToolExtensions::new()),
                cancel: CancellationToken::new(),
            };
            let out = engine
                .tools()
                .execute(
                    "websearch",
                    json!({ "query": query, "numResults": limit }),
                    &ctx,
                )
                .await
                .map_err(|e| (-32_000, e.to_string()))?;
            Ok(json!({
                "text": out.as_combined_text(),
                "metadata": out.metadata,
            }))
        }
        "fs.list" => {
            require_full_tool_profile(engine)?;
            let sub = params
                .get("path")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let ws = workspace.to_path_buf();
            let entries = tokio::task::spawn_blocking(move || {
                resolve_location_root(&ws)?;
                list_directory(&ws, sub.as_deref())
            })
            .await
            .map_err(|e| (-32_000, e.to_string()))?
            .map_err(|e| (-32_000, e.to_string()))?;
            Ok(json!({ "entries": entries }))
        }
        "fs.find" => {
            require_full_tool_profile(engine)?;
            let input: FsFindInput = serde_json::from_value(params)
                .map_err(|e| (-32_602, format!("Invalid fs.find input: {e}")))?;
            let ws = workspace.to_path_buf();
            let entries = tokio::task::spawn_blocking(move || {
                resolve_location_root(&ws)?;
                pigu_pty::fs::find_entries(&ws, &input)
            })
            .await
            .map_err(|e| (-32_000, e.to_string()))?
            .map_err(|e| (-32_000, e.to_string()))?;
            Ok(json!({ "entries": entries }))
        }
        "fs.read" => {
            require_full_tool_profile(engine)?;
            let rel = req_str(&params, "path")?.to_owned();
            let ws = workspace.to_path_buf();
            let content = tokio::task::spawn_blocking(move || {
                resolve_location_root(&ws)?;
                let resolved = resolve_confined_file(&ws, &rel)?;
                std::fs::read_to_string(&resolved.real_path).map_err(pigu_pty::HostError::Io)
            })
            .await
            .map_err(|e| (-32_000, e.to_string()))?
            .map_err(|e| (-32_000, e.to_string()))?;
            Ok(json!({ "content": content }))
        }
        "fs.write" => {
            require_full_tool_profile(engine)?;
            let rel = req_str(&params, "path")?.to_owned();
            let content = params
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| (-32_602, "Missing `content` string".to_owned()))?
                .to_owned();
            let ws = workspace.to_path_buf();
            let res = tokio::task::spawn_blocking(move || {
                resolve_location_root(&ws)?;
                fs_write_file(&ws, &rel, content.as_bytes())
            })
            .await
            .map_err(|e| (-32_000, e.to_string()))?
            .map_err(|e| (-32_000, e.to_string()))?;
            serde_json::to_value(&res).map_err(|e| (-32_000, e.to_string()))
        }
        "vcs.status" => {
            require_full_tool_profile(engine)?;
            let ws = workspace.to_path_buf();
            let status = tokio::task::spawn_blocking(move || {
                resolve_location_root(&ws)?;
                vcs_status(&ws)
            })
            .await
            .map_err(|e| (-32_000, e.to_string()))?
            .map_err(|e| (-32_000, e.to_string()))?;
            Ok(json!({ "files": status }))
        }
        "vcs.branches" => {
            require_full_tool_profile(engine)?;
            let ws = workspace.to_path_buf();
            let branches = tokio::task::spawn_blocking(move || {
                resolve_location_root(&ws)?;
                vcs_branches(&ws, None, None)
            })
            .await
            .map_err(|e| (-32_000, e.to_string()))?
            .map_err(|e| (-32_000, e.to_string()))?;
            Ok(json!({ "branches": branches }))
        }
        "vcs.diff" => {
            require_full_tool_profile(engine)?;
            let ws = workspace.to_path_buf();
            let diffs = tokio::task::spawn_blocking(move || {
                resolve_location_root(&ws)?;
                vcs_diff(&ws, VcsMode::Working, &DiffOptions::default())
            })
            .await
            .map_err(|e| (-32_000, e.to_string()))?
            .map_err(|e| (-32_000, e.to_string()))?;
            Ok(json!({ "files": diffs }))
        }
        "permission.list" => {
            let list = match params.get("sessionID").and_then(Value::as_str) {
                Some(sid) if !sid.is_empty() => engine.permissions().list_for_session(sid).await,
                _ => engine.permissions().list_all().await,
            };
            Ok(json!({ "requests": list }))
        }
        "permission.reply" => {
            let sid = req_str(&params, "sessionID")?;
            let req_id = req_str(&params, "requestID")?;
            let decision_val = params
                .get("decision")
                .cloned()
                .ok_or_else(|| (-32_602, "Missing `decision`".to_owned()))?;
            let decision: PermissionReplyDecision = serde_json::from_value(decision_val)
                .map_err(|e| (-32_602, format!("Invalid `decision`: {e}")))?;
            let message = params
                .get("message")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            engine
                .permissions()
                .reply(sid, req_id, decision, message)
                .await
                .map_err(|e| map_core_err(&e))?;
            Ok(json!({ "ok": true }))
        }
        "form.list" => {
            let forms = match params.get("sessionID").and_then(Value::as_str) {
                Some(sid) if !sid.is_empty() => engine.forms().list_for_session(sid).await,
                _ => engine.forms().list_pending().await,
            };
            Ok(json!({ "forms": forms }))
        }
        "form.reply" => {
            let sid = req_str(&params, "sessionID")?;
            let form_id = req_str(&params, "formID")?;
            let answers = params.get("answers").cloned().unwrap_or_else(|| json!({}));
            engine
                .forms()
                .reply(sid, form_id, answers)
                .await
                .map_err(|e| map_core_err(&e))?;
            Ok(json!({ "ok": true }))
        }
        "form.cancel" => {
            let sid = req_str(&params, "sessionID")?;
            let form_id = req_str(&params, "formID")?;
            engine
                .forms()
                .cancel(sid, form_id)
                .await
                .map_err(|e| map_core_err(&e))?;
            Ok(json!({ "ok": true }))
        }
        "events.subscribe" => {
            let types: Option<HashSet<String>> =
                params.get("types").and_then(Value::as_array).map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToOwned::to_owned)
                        .collect()
                });
            let session_id = params
                .get("sessionID")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            if let Ok(mut guard) = sub_state.write() {
                guard.enabled = true;
                guard.types = types;
                guard.session_id = session_id;
            }
            Ok(json!({ "subscribed": true }))
        }
        "events.unsubscribe" => {
            if let Ok(mut guard) = sub_state.write() {
                guard.enabled = false;
                guard.types = None;
                guard.session_id = None;
            }
            Ok(json!({ "subscribed": false }))
        }
        other => Err((-32_601, format!("Method not found: {other}"))),
    }
}

fn require_full_tool_profile(engine: &SessionEngine) -> std::result::Result<(), (i32, String)> {
    if engine.default_tool_profile() != ToolProfile::Full {
        return Err((
            -32_003,
            format!(
                "Host filesystem/VCS RPC methods are disabled under toolProfile `{}`",
                engine.default_tool_profile().as_str()
            ),
        ));
    }
    Ok(())
}

fn req_str<'a>(params: &'a Value, field: &str) -> std::result::Result<&'a str, (i32, String)> {
    params
        .get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| (-32_602, format!("Missing or empty `{field}`")))
}

fn map_core_err(err: &pigu_core::CoreError) -> (i32, String) {
    (-32_000, err.to_string())
}

fn rpc_result(id: &Value, result: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn rpc_error(id: &Value, code: i32, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use tempfile::TempDir;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex};

    use super::*;

    async fn send_recv(
        req: &Value,
        client_in: &mut tokio::io::DuplexStream,
        reader: &mut BufReader<tokio::io::DuplexStream>,
    ) -> Value {
        client_in
            .write_all(format!("{req}\n").as_bytes())
            .await
            .unwrap();
        client_in.flush().await.unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        serde_json::from_str::<Value>(&line).unwrap()
    }

    #[tokio::test]
    async fn stdio_rpc_handles_initialize_agents_tools_sessions_and_shutdown() {
        let dir = TempDir::new().unwrap();
        let workspace = dir.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();
        let engine = SessionEngine::new(
            SessionEngineConfig {
                default_directory: workspace.clone(),
                home_dir: dir.path().join("home"),
                config_dir: dir.path().join("config"),
                memory_data_dir: dir.path().join("data"),
                auto_approve_permissions: true,
                ..SessionEngineConfig::default()
            },
            db,
            ProviderRegistry::empty(),
            McpManager::new(),
        );

        let (mut client_in, server_in) = duplex(16 * 1024);
        let (server_out, client_out) = duplex(16 * 1024);
        let rpc_paths = RpcPaths {
            workspace,
            config_dir: dir.path().join("config"),
            home_dir: dir.path().join("home"),
        };
        let server_task = tokio::spawn(serve_rpc_io(
            engine,
            rpc_paths,
            BufReader::new(server_in),
            server_out,
        ));

        let mut reader = BufReader::new(client_out);

        let init = send_recv(
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize" }),
            &mut client_in,
            &mut reader,
        )
        .await;
        assert_eq!(init["result"]["capabilities"]["callbackTools"], true);

        let reg_agent = send_recv(
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "agent.register",
                "params": { "id": "rpc-agent", "name": "RPC Bot", "prompt": "Be concise." }
            }),
            &mut client_in,
            &mut reader,
        )
        .await;
        assert_eq!(reg_agent["result"]["agent"]["id"], "rpc-agent");

        let reg_tool = send_recv(
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tool.register",
                "params": {
                    "name": "rpc_echo",
                    "description": "Echo input back",
                    "parameters": { "type": "object", "properties": { "msg": { "type": "string" } } }
                }
            }),
            &mut client_in,
            &mut reader,
        )
        .await;
        assert_eq!(reg_tool["result"]["tool"]["name"], "rpc_echo");

        let created = send_recv(
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "session.create",
                "params": { "agent": "rpc-agent", "system": "Use rpc_echo when asked." }
            }),
            &mut client_in,
            &mut reader,
        )
        .await;
        assert!(created["result"]["session"]["id"].as_str().is_some());

        let bye = send_recv(
            &json!({ "jsonrpc": "2.0", "id": 5, "method": "shutdown" }),
            &mut client_in,
            &mut reader,
        )
        .await;
        assert_eq!(bye["result"]["ok"], true);

        server_task.await.unwrap().unwrap();
    }
}
