//! Pure-Rust loopback Streamable-HTTP MCP Bridge exposing Pigu's built-in multi-agent
//! (`subagent`, `subagent_create`, `subagent_list`, `swarm_manage`, `swarm_post`, `swarm_task`),
//! workbench (`memory_*`, `sandbox_*`, `browser_*`, `skill`), and configured external
//! MCP tools to local native CLI engines (Codex, Claude Code, `OpenCode`, Antigravity, DSH).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use pigu_tools::{ToolContext, ToolRegistry};
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use tracing::{debug, warn};
use uuid::Uuid;

/// Active per-step lease context bound to one ephemeral `/mcp/{token}` route.
#[derive(Clone)]
pub struct McpBridgeLeaseSpec {
    /// Tool execution context tied to the calling Pigu session & workspace.
    pub tool_ctx: ToolContext,
    /// Expose `subagent`, `subagent_create`, `subagent_list`.
    pub enable_subagent: bool,
    /// Expose `swarm_manage`, `swarm_post`, `swarm_task`.
    pub enable_swarm: bool,
    /// Collaboration & memory instructions returned in MCP `initialize.result.instructions`.
    pub instructions: String,
}

/// RAII handle for an active MCP bridge lease; unregisters the token automatically on drop.
pub struct McpBridgeLease {
    token: String,
    mcp_url: String,
    leases: Arc<RwLock<HashMap<String, McpBridgeLeaseSpec>>>,
}

impl McpBridgeLease {
    /// Loopback Streamable-HTTP MCP endpoint URL (`http://127.0.0.1:<port>/mcp/<token>`).
    #[must_use]
    pub fn mcp_url(&self) -> &str {
        &self.mcp_url
    }
}

impl Drop for McpBridgeLease {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.leases.write() {
            guard.remove(&self.token);
        }
    }
}

#[derive(Clone)]
struct BridgeState {
    tools: ToolRegistry,
    leases: Arc<RwLock<HashMap<String, McpBridgeLeaseSpec>>>,
}

/// Lazy-started loopback MCP HTTP server owned by [`crate::SessionEngine`].
#[derive(Clone)]
pub struct BuiltinMcpBridge {
    tools: ToolRegistry,
    leases: Arc<RwLock<HashMap<String, McpBridgeLeaseSpec>>>,
    addr: Arc<OnceCell<SocketAddr>>,
}

impl BuiltinMcpBridge {
    /// Creates a new bridge bound to `tools` (the HTTP listener binds lazily on first lease).
    #[must_use]
    pub fn new(tools: ToolRegistry) -> Self {
        Self {
            tools,
            leases: Arc::new(RwLock::new(HashMap::new())),
            addr: Arc::new(OnceCell::new()),
        }
    }

    /// Acquires an ephemeral per-step MCP lease and starts the loopback listener if needed.
    pub async fn acquire_lease(&self, spec: McpBridgeLeaseSpec) -> std::io::Result<McpBridgeLease> {
        let addr = self
            .addr
            .get_or_try_init(|| async {
                let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
                let local_addr = listener.local_addr()?;
                let state = BridgeState {
                    tools: self.tools.clone(),
                    leases: Arc::clone(&self.leases),
                };
                let app = Router::new()
                    .route(
                        "/mcp/{token}",
                        post(handle_mcp_post)
                            .get(handle_mcp_get)
                            .delete(handle_mcp_delete),
                    )
                    .with_state(state);
                tokio::spawn(async move {
                    if let Err(err) = axum::serve(listener, app).await {
                        warn!(error = %err, "builtin MCP bridge server exited unexpectedly");
                    }
                });
                debug!(addr = %local_addr, "started pure-Rust Pigu Built-in MCP Bridge");
                Ok::<SocketAddr, std::io::Error>(local_addr)
            })
            .await?;

        let token = Uuid::new_v4().simple().to_string();
        if let Ok(mut guard) = self.leases.write() {
            guard.insert(token.clone(), spec);
        }
        let mcp_url = format!("http://127.0.0.1:{}/mcp/{token}", addr.port());
        Ok(McpBridgeLease {
            token,
            mcp_url,
            leases: Arc::clone(&self.leases),
        })
    }
}

/// Returns `true` when `tool_name` should be exposed through the Pigu Built-in MCP Bridge.
#[must_use]
pub fn should_expose_tool_to_bridge(
    tool_name: &str,
    enable_subagent: bool,
    enable_swarm: bool,
) -> bool {
    if matches!(tool_name, "subagent" | "subagent_create" | "subagent_list") {
        return enable_subagent;
    }
    if matches!(tool_name, "swarm_manage" | "swarm_post" | "swarm_task") {
        return enable_swarm;
    }
    if matches!(
        tool_name,
        "memory_list"
            | "memory_save"
            | "memory_delete"
            | "skill"
            | "sandbox_preview"
            | "render_html"
    ) {
        return true;
    }
    tool_name.starts_with("sandbox_")
        || tool_name.starts_with("browser_")
        || tool_name.starts_with("mcp_")
}

async fn handle_mcp_get() -> StatusCode {
    StatusCode::METHOD_NOT_ALLOWED
}

async fn handle_mcp_delete(
    State(state): State<BridgeState>,
    Path(token): Path<String>,
) -> StatusCode {
    if let Ok(mut guard) = state.leases.write() {
        guard.remove(&token);
    }
    StatusCode::NO_CONTENT
}

async fn handle_mcp_post(
    State(state): State<BridgeState>,
    Path(token): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    let lease = state
        .leases
        .read()
        .ok()
        .and_then(|guard| guard.get(&token).cloned());
    let Some(lease) = lease else {
        return (
            StatusCode::NOT_FOUND,
            axum::Json(json!({
                "jsonrpc": "2.0",
                "error": { "code": -32001, "message": "Invalid or expired Pigu MCP bridge lease" },
                "id": null
            })),
        )
            .into_response();
    };

    let Ok(payload) = serde_json::from_slice::<Value>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({
                "jsonrpc": "2.0",
                "error": { "code": -32700, "message": "Invalid JSON-RPC payload" },
                "id": null
            })),
        )
            .into_response();
    };

    let mut headers = HeaderMap::new();
    if let Ok(hv) = HeaderValue::from_str(&token) {
        headers.insert("mcp-session-id", hv);
    }

    if let Some(batch) = payload.as_array() {
        let mut responses = Vec::new();
        for item in batch {
            if let Some(resp) = handle_single_jsonrpc(&state.tools, &lease, item).await {
                responses.push(resp);
            }
        }
        if responses.is_empty() {
            return (StatusCode::ACCEPTED, headers).into_response();
        }
        return (StatusCode::OK, headers, axum::Json(Value::Array(responses))).into_response();
    }

    match handle_single_jsonrpc(&state.tools, &lease, &payload).await {
        Some(resp) => (StatusCode::OK, headers, axum::Json(resp)).into_response(),
        None => (StatusCode::ACCEPTED, headers).into_response(),
    }
}

async fn handle_single_jsonrpc(
    tools: &ToolRegistry,
    lease: &McpBridgeLeaseSpec,
    msg: &Value,
) -> Option<Value> {
    let id = msg.get("id")?.clone();
    let method = msg
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();

    match method {
        "initialize" => {
            let requested = msg
                .get("params")
                .and_then(|p| p.get("protocolVersion"))
                .and_then(Value::as_str)
                .unwrap_or("2025-03-26");
            let protocol_version = match requested {
                "2025-06-18" | "2025-03-26" | "2024-11-05" => requested,
                _ => "2025-03-26",
            };
            Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": protocol_version,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "pigu-builtin",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "instructions": lease.instructions,
                }
            }))
        }
        "ping" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {}
        })),
        "tools/list" => {
            let defs = tools.definitions_for(&lease.tool_ctx).await;
            let mcp_tools: Vec<Value> = defs
                .into_iter()
                .filter(|d| {
                    tools.is_sdk_tool(&d.name)
                        || should_expose_tool_to_bridge(
                            &d.name,
                            lease.enable_subagent,
                            lease.enable_swarm,
                        )
                })
                .map(|d| {
                    json!({
                        "name": d.name,
                        "description": d.description,
                        "inputSchema": normalize_input_schema(d.parameters),
                    })
                })
                .collect();
            Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": mcp_tools }
            }))
        }
        "tools/call" => {
            let params = msg.get("params").and_then(Value::as_object);
            let tool_name = params
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if tool_name.is_empty() {
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32602, "message": "Missing tool name in tools/call" }
                }));
            }
            if !tools.is_sdk_tool(tool_name)
                && !should_expose_tool_to_bridge(
                    tool_name,
                    lease.enable_subagent,
                    lease.enable_swarm,
                )
            {
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "isError": true,
                        "content": [{
                            "type": "text",
                            "text": format!("Pigu MCP tool `{tool_name}` is not enabled for this session's collaboration mode")
                        }]
                    }
                }));
            }
            let args = params
                .and_then(|p| p.get("arguments"))
                .cloned()
                .unwrap_or_else(|| json!({}));

            match tools.execute(tool_name, args, &lease.tool_ctx).await {
                Ok(out) => {
                    let mut content = Vec::new();
                    for item in out.content {
                        match item {
                            pigu_schema::session::ToolOutputContent::Text { text } => {
                                content.push(json!({ "type": "text", "text": text }));
                            }
                            pigu_schema::session::ToolOutputContent::Image { mime, data } => {
                                content.push(json!({
                                    "type": "image",
                                    "mimeType": mime,
                                    "data": data,
                                }));
                            }
                            pigu_schema::session::ToolOutputContent::File { uri, mime, name } => {
                                content.push(json!({
                                    "type": "text",
                                    "text": format!("File attachment: {} ({mime}) -> {uri}", name.unwrap_or_default()),
                                }));
                            }
                        }
                    }
                    if content.is_empty() {
                        content.push(json!({ "type": "text", "text": "OK" }));
                    }
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "isError": false,
                            "content": content,
                        }
                    }))
                }
                Err(err) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "isError": true,
                        "content": [{ "type": "text", "text": err.to_string() }]
                    }
                })),
            }
        }
        other => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("Unsupported MCP method: {other}") }
        })),
    }
}

fn normalize_input_schema(schema: Value) -> Value {
    match schema {
        Value::Object(mut map) => {
            map.entry("type".to_owned())
                .or_insert_with(|| Value::String("object".to_owned()));
            map.entry("properties".to_owned())
                .or_insert_with(|| json!({}));
            Value::Object(map)
        }
        _ => json!({ "type": "object", "properties": {} }),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use async_trait::async_trait;
    use pigu_pty::memory::{MemoryStore, MemoryStoreConfig};
    use pigu_pty::skill::SkillDiscoveryConfig;
    use pigu_tools::{McpManager, TodoStore, Tool, ToolOutput, ToolResult};
    use tokio_util::sync::CancellationToken;

    use super::*;

    struct EchoTool(&'static str);

    #[async_trait]
    impl Tool for EchoTool {
        fn name(&self) -> &'static str {
            self.0
        }

        fn description(&self) -> &'static str {
            "Test echo tool"
        }

        fn parameters_schema(&self) -> Value {
            json!({
                "type": "object",
                "properties": { "msg": { "type": "string" } },
                "required": ["msg"]
            })
        }

        async fn execute(&self, input: Value, _ctx: &ToolContext) -> ToolResult<ToolOutput> {
            let msg = input.get("msg").and_then(Value::as_str).unwrap_or("");
            Ok(ToolOutput::text(format!("{}:{msg}", self.0)))
        }
    }

    fn test_ctx(dir: &std::path::Path) -> ToolContext {
        ToolContext {
            session_id: "ses_test".to_owned(),
            project_id: "proj_test".to_owned(),
            cwd: dir.to_path_buf(),
            is_top_level_session: true,
            home_dir: dir.to_path_buf(),
            memory: MemoryStore::new(MemoryStoreConfig {
                data_dir: dir.join("mem"),
                home_dir: dir.to_path_buf(),
                config_dir: dir.join("cfg"),
            }),
            skill_config: SkillDiscoveryConfig {
                home_dir: dir.to_path_buf(),
                config_dir: dir.join("cfg"),
            },
            todos: TodoStore::new(),
            http_client: pigu_providers::ProviderRegistry::empty()
                .http_client()
                .clone(),
            permission_checker: None,
            form_prompter: None,
            session_metadata: None,
            turn_metadata: None,
            extensions: Arc::new(pigu_tools::ToolExtensions::new()),
            cancel: CancellationToken::new(),
        }
    }

    #[tokio::test]
    async fn serves_streamable_http_initialize_list_and_call_for_subagent_and_swarm() {
        let dir = tempfile::TempDir::new().unwrap();
        let registry = ToolRegistry::with_defaults(McpManager::new());
        registry.register_tool(Arc::new(EchoTool("subagent")));
        registry.register_tool(Arc::new(EchoTool("subagent_create")));
        registry.register_tool(Arc::new(EchoTool("swarm_manage")));

        let bridge = BuiltinMcpBridge::new(registry);
        let lease = bridge
            .acquire_lease(McpBridgeLeaseSpec {
                tool_ctx: test_ctx(dir.path()),
                enable_subagent: true,
                enable_swarm: false,
                instructions: "Subagent mode active".to_owned(),
            })
            .await
            .unwrap();

        let client = pigu_providers::ProviderRegistry::empty()
            .http_client()
            .clone();

        // 1. initialize
        let init_resp: Value = client
            .post(lease.mcp_url())
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": "2025-06-18" }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(init_resp["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(init_resp["result"]["instructions"], "Subagent mode active");

        // 2. tools/list exposes subagent & subagent_create, hides swarm_manage
        let list_resp: Value = client
            .post(lease.mcp_url())
            .json(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let names: Vec<&str> = list_resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(names.contains(&"subagent"));
        assert!(names.contains(&"subagent_create"));
        assert!(names.contains(&"render_html"));
        assert!(!names.contains(&"swarm_manage"));

        // 3. tools/call executes subagent
        let call_resp: Value = client
            .post(lease.mcp_url())
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "subagent", "arguments": { "msg": "hi-codex" } }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(call_resp["result"]["isError"], false);
        assert_eq!(
            call_resp["result"]["content"][0]["text"],
            "subagent:hi-codex"
        );

        // 4. Dropping the lease immediately revokes the route (404)
        let url = lease.mcp_url().to_owned();
        drop(lease);
        let after = client
            .post(&url)
            .json(&json!({ "jsonrpc": "2.0", "id": 4, "method": "ping" }))
            .send()
            .await
            .unwrap();
        assert_eq!(after.status(), StatusCode::NOT_FOUND);
        let _ = PathBuf::new();
    }
}
