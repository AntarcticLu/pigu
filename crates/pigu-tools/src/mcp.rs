//! Native Rust Model Context Protocol (MCP) client supporting both:
//! 1. Local `stdio` child processes (newline-delimited JSON-RPC 2.0 with clean kill-on-drop)
//! 2. Remote Streamable HTTP / SSE endpoints (JSON-RPC 2.0 + `mcp-session-id` + SSE frame decoding)

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use pigu_schema::mcp::{
    McpResourceCatalogEntry, McpResourceInfo, McpResourceTemplateCatalogEntry,
    McpResourceTemplateInfo, McpServerConfig, McpServerInfo, McpStatus, McpToolInfo,
};
use pigu_schema::session::ToolOutputContent;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

use crate::error::{ToolError, ToolResult};
use crate::traits::{Tool, ToolContext, ToolOutput};

const DEFAULT_MCP_TIMEOUT_MS: u64 = 30_000;
const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Active MCP transport client connection.
enum McpTransport {
    Stdio(Arc<StdioMcpClient>),
    Remote(Arc<HttpMcpClient>),
}

impl McpTransport {
    async fn request(&self, method: &str, params: Value, timeout_ms: u64) -> ToolResult<Value> {
        match self {
            Self::Stdio(client) => client.request(method, params, timeout_ms).await,
            Self::Remote(client) => client.request(method, params, timeout_ms).await,
        }
    }

    async fn notify(&self, method: &str, params: Value) -> ToolResult<()> {
        match self {
            Self::Stdio(client) => client.notify(method, params).await,
            Self::Remote(client) => client.notify(method, params).await,
        }
    }

    async fn shutdown(&self) {
        if let Self::Stdio(client) = self {
            client.shutdown().await;
        }
    }
}

struct StdioIo {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

/// JSON-RPC 2.0 stdio transport client communicating with one local MCP subprocess.
struct StdioMcpClient {
    server_name: String,
    io: Mutex<StdioIo>,
    next_id: AtomicU64,
}

impl StdioMcpClient {
    fn spawn(
        server_name: String,
        command: &[String],
        env: &BTreeMap<String, String>,
        cwd: Option<&str>,
    ) -> ToolResult<Self> {
        let (program, args) = command
            .split_first()
            .ok_or_else(|| ToolError::McpProtocol {
                server: server_name.clone(),
                message: "empty MCP command vector".to_owned(),
            })?;

        let mut cmd = Command::new(program);
        cmd.args(args)
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn().map_err(|e| ToolError::McpProtocol {
            server: server_name.clone(),
            message: format!("failed to spawn `{program}`: {e}"),
        })?;
        let stdin = child.stdin.take().ok_or_else(|| ToolError::McpProtocol {
            server: server_name.clone(),
            message: "stdio stdin unavailable".to_owned(),
        })?;
        let stdout = child.stdout.take().ok_or_else(|| ToolError::McpProtocol {
            server: server_name.clone(),
            message: "stdio stdout unavailable".to_owned(),
        })?;

        Ok(Self {
            server_name,
            io: Mutex::new(StdioIo {
                child,
                stdin,
                stdout: BufReader::new(stdout),
            }),
            next_id: AtomicU64::new(1),
        })
    }

    async fn notify(&self, method: &str, params: Value) -> ToolResult<()> {
        let mut io = self.io.lock().await;
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let line = format!("{payload}\n");
        io.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| ToolError::McpProtocol {
                server: self.server_name.clone(),
                message: format!("write notification failed: {e}"),
            })?;
        io.stdin.flush().await.map_err(|e| ToolError::McpProtocol {
            server: self.server_name.clone(),
            message: format!("flush notification failed: {e}"),
        })?;
        Ok(())
    }

    async fn request(&self, method: &str, params: Value, timeout_ms: u64) -> ToolResult<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let line = format!("{payload}\n");
        let server_name = self.server_name.clone();

        tokio::time::timeout(Duration::from_millis(timeout_ms), async {
            let mut io = self.io.lock().await;
            io.stdin
                .write_all(line.as_bytes())
                .await
                .map_err(|e| ToolError::McpProtocol {
                    server: server_name.clone(),
                    message: format!("write failed: {e}"),
                })?;
            io.stdin.flush().await.map_err(|e| ToolError::McpProtocol {
                server: server_name.clone(),
                message: format!("flush failed: {e}"),
            })?;

            let mut buf = String::new();
            loop {
                buf.clear();
                let n =
                    io.stdout
                        .read_line(&mut buf)
                        .await
                        .map_err(|e| ToolError::McpProtocol {
                            server: server_name.clone(),
                            message: format!("read failed: {e}"),
                        })?;
                if n == 0 {
                    return Err(ToolError::McpProtocol {
                        server: server_name.clone(),
                        message: "MCP server closed stdout unexpectedly".to_owned(),
                    });
                }
                let trimmed = buf.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                if msg.get("id").and_then(Value::as_u64) != Some(id) {
                    continue;
                }
                if let Some(err) = msg.get("error") {
                    let msg_text = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown MCP error");
                    return Err(ToolError::McpProtocol {
                        server: server_name.clone(),
                        message: msg_text.to_owned(),
                    });
                }
                return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
        })
        .await
        .map_err(|_| ToolError::McpProtocol {
            server: self.server_name.clone(),
            message: format!("request `{method}` timed out after {timeout_ms}ms"),
        })?
    }

    async fn shutdown(&self) {
        let mut io = self.io.lock().await;
        let _ = io.child.kill().await;
    }
}

/// Streamable HTTP / SSE MCP transport client.
struct HttpMcpClient {
    server_name: String,
    url: String,
    headers: BTreeMap<String, String>,
    client: reqwest::Client,
    session_id: Mutex<Option<String>>,
    next_id: AtomicU64,
}

impl HttpMcpClient {
    fn new(
        server_name: String,
        url: String,
        headers: BTreeMap<String, String>,
        client: reqwest::Client,
    ) -> Self {
        Self {
            server_name,
            url,
            headers,
            client,
            session_id: Mutex::new(None),
            next_id: AtomicU64::new(1),
        }
    }

    async fn notify(&self, method: &str, params: Value) -> ToolResult<()> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let session = self.session_id.lock().await.clone();
        let mut req = self
            .client
            .post(&self.url)
            .header("accept", "application/json, text/event-stream")
            .json(&payload);
        if let Some(sid) = session {
            req = req.header("mcp-session-id", sid);
        }
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        let _ = req.timeout(Duration::from_secs(10)).send().await;
        Ok(())
    }

    async fn request(&self, method: &str, params: Value, timeout_ms: u64) -> ToolResult<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let session = self.session_id.lock().await.clone();
        let mut req = self
            .client
            .post(&self.url)
            .header("accept", "application/json, text/event-stream")
            .timeout(Duration::from_millis(timeout_ms))
            .json(&payload);
        if let Some(sid) = session {
            req = req.header("mcp-session-id", sid);
        }
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }

        let resp = req.send().await.map_err(|e| ToolError::McpProtocol {
            server: self.server_name.clone(),
            message: format!("HTTP MCP request failed: {e}"),
        })?;
        let status = resp.status();
        if let Some(new_sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            *self.session_id.lock().await = Some(new_sid.to_owned());
        }
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let body = resp.text().await.map_err(|e| ToolError::McpProtocol {
            server: self.server_name.clone(),
            message: format!("failed reading HTTP MCP body: {e}"),
        })?;
        if !status.is_success() {
            return Err(ToolError::McpProtocol {
                server: self.server_name.clone(),
                message: format!("HTTP {}: {body}", status.as_u16()),
            });
        }

        let rpc_val = if content_type.contains("text/event-stream") {
            extract_sse_jsonrpc_response(&body, id).ok_or_else(|| ToolError::McpProtocol {
                server: self.server_name.clone(),
                message: "SSE response contained no matching JSON-RPC payload".to_owned(),
            })?
        } else {
            serde_json::from_str::<Value>(&body).map_err(|e| ToolError::McpProtocol {
                server: self.server_name.clone(),
                message: format!("invalid JSON-RPC response: {e}"),
            })?
        };

        if let Some(err) = rpc_val.get("error") {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown remote MCP error");
            return Err(ToolError::McpProtocol {
                server: self.server_name.clone(),
                message: msg.to_owned(),
            });
        }
        Ok(rpc_val.get("result").cloned().unwrap_or(Value::Null))
    }
}

fn extract_sse_jsonrpc_response(sse_body: &str, expected_id: u64) -> Option<Value> {
    let mut fallback = None;
    for line in sse_body.lines() {
        let trimmed = line.trim();
        let Some(data) = trimmed.strip_prefix("data:") else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(data.trim()) else {
            continue;
        };
        if val.get("id").and_then(Value::as_u64) == Some(expected_id) {
            return Some(val);
        }
        if val.get("result").is_some() || val.get("error").is_some() {
            fallback = Some(val);
        }
    }
    fallback
}

struct ManagedServer {
    config: McpServerConfig,
    status: McpStatus,
    transport: Option<McpTransport>,
    tools: Vec<McpToolInfo>,
    resources: Vec<McpResourceInfo>,
    resource_templates: Vec<McpResourceTemplateInfo>,
}

/// Manages all configured local (stdio) and remote (HTTP/SSE) MCP servers and exports their tools.
#[derive(Clone)]
pub struct McpManager {
    servers: Arc<Mutex<BTreeMap<String, ManagedServer>>>,
    client: reqwest::Client,
}

impl Default for McpManager {
    fn default() -> Self {
        Self::new()
    }
}

impl McpManager {
    /// Creates an empty MCP manager.
    #[must_use]
    pub fn new() -> Self {
        Self {
            servers: Arc::new(Mutex::new(BTreeMap::new())),
            client: reqwest::Client::new(),
        }
    }

    /// Registers an MCP server config without immediately connecting (used for non-blocking startup hydration).
    pub async fn register_only(&self, name: String, config: McpServerConfig) {
        let mut guard = self.servers.lock().await;
        guard.insert(
            name,
            ManagedServer {
                config,
                status: McpStatus::Disabled,
                transport: None,
                tools: Vec::new(),
                resources: Vec::new(),
                resource_templates: Vec::new(),
            },
        );
    }

    /// Loads MCP server definitions from global/project `pigu.json`, `opencode.json`, `.mcp.json`,
    /// and external P3 plugin manifests (`plugins/*/plugin.json`) into this manager and returns
    /// the names of enabled servers that should be connected in the background.
    pub async fn load_from_config_dirs(
        &self,
        home_dir: &Path,
        config_dir: &Path,
        project_dir: Option<&Path>,
    ) -> Vec<String> {
        let mut discovered: BTreeMap<String, McpServerConfig> = BTreeMap::new();
        let mut files = vec![
            home_dir
                .join(".config")
                .join("opencode")
                .join("opencode.json"),
            config_dir.join("opencode.json"),
            config_dir.join("pigu.json"),
        ];
        if let Some(proj) = project_dir {
            files.push(proj.join(".mcp.json"));
            files.push(proj.join("opencode.json"));
            files.push(proj.join("pigu.json"));
        }
        for path in files {
            if let Ok(raw) = std::fs::read_to_string(&path)
                && let Ok(doc) = serde_json::from_str::<Value>(&pigu_providers::strip_jsonc(&raw))
            {
                collect_mcp_entries_from_doc(&doc, &mut discovered);
            }
        }

        // Also load any MCP servers declared inside installed P3 external plugin manifests.
        let mut plugin_roots = Vec::new();
        if let Some(override_dir) = std::env::var_os("PIGU_PLUGINS_DIR")
            && !override_dir.is_empty()
        {
            plugin_roots.push(std::path::PathBuf::from(override_dir));
        }
        plugin_roots.push(config_dir.join("plugins"));
        plugin_roots.push(home_dir.join(".config").join("opencode").join("plugins"));
        for root in plugin_roots {
            let Ok(entries) = std::fs::read_dir(&root) else {
                continue;
            };
            for entry in entries.flatten() {
                let dir = entry.path();
                if !dir.is_dir() {
                    continue;
                }
                let Some(manifest) = ["plugin.json", "manifest.json"]
                    .into_iter()
                    .map(|n| dir.join(n))
                    .find(|p| p.is_file())
                else {
                    continue;
                };
                if let Ok(raw) = std::fs::read_to_string(&manifest)
                    && let Ok(doc) = serde_json::from_str::<Value>(&raw)
                {
                    collect_mcp_entries_from_doc(&doc, &mut discovered);
                }
            }
        }

        let mut to_connect = Vec::new();
        for (name, cfg) in discovered {
            let enabled = cfg.is_enabled();
            self.register_only(name.clone(), cfg).await;
            if enabled {
                to_connect.push(name);
            }
        }
        to_connect
    }

    /// Registers or replaces an MCP server config and connects immediately when `config.is_enabled()`.
    pub async fn add_server(&self, name: String, config: McpServerConfig) -> ToolResult<()> {
        let auto_connect = config.is_enabled();
        let previous = {
            let mut guard = self.servers.lock().await;
            guard.insert(
                name.clone(),
                ManagedServer {
                    config,
                    status: McpStatus::Disabled,
                    transport: None,
                    tools: Vec::new(),
                    resources: Vec::new(),
                    resource_templates: Vec::new(),
                },
            )
        };
        if let Some(prev) = previous
            && let Some(t) = prev.transport
        {
            t.shutdown().await;
        }
        if auto_connect {
            // Do not fail registration if initial handshake fails; status records Failed { error }.
            let _ = self.connect(&name).await;
        }
        Ok(())
    }

    /// Removes a configured MCP server and kills its child process if running.
    pub async fn remove_server(&self, name: &str) -> ToolResult<()> {
        let removed = {
            let mut guard = self.servers.lock().await;
            guard.remove(name)
        };
        let Some(entry) = removed else {
            return Err(ToolError::McpNotFound(name.to_owned()));
        };
        if let Some(t) = entry.transport {
            t.shutdown().await;
        }
        Ok(())
    }

    /// Connects (or reconnects) a configured MCP server, completing `initialize` + `tools/list` + `resources/list`.
    pub async fn connect(&self, name: &str) -> ToolResult<()> {
        let config = {
            let guard = self.servers.lock().await;
            guard
                .get(name)
                .map(|s| s.config.clone())
                .ok_or_else(|| ToolError::McpNotFound(name.to_owned()))?
        };

        let timeout_ms = match &config {
            McpServerConfig::Local { timeout, .. } | McpServerConfig::Remote { timeout, .. } => {
                timeout.unwrap_or(DEFAULT_MCP_TIMEOUT_MS)
            }
        };

        let transport_res = match &config {
            McpServerConfig::Local {
                command,
                environment,
                cwd,
                ..
            } => StdioMcpClient::spawn(name.to_owned(), command, environment, cwd.as_deref())
                .map(|c| McpTransport::Stdio(Arc::new(c))),
            McpServerConfig::Remote { url, headers, .. } => {
                Ok(McpTransport::Remote(Arc::new(HttpMcpClient::new(
                    name.to_owned(),
                    url.clone(),
                    headers.clone(),
                    self.client.clone(),
                ))))
            }
        };

        let transport = match transport_res {
            Ok(t) => t,
            Err(err) => {
                self.set_failed(name, err.to_string()).await;
                return Err(err);
            }
        };

        // Handshake: initialize -> notifications/initialized
        let init_params = json!({
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": "pigu", "version": env!("CARGO_PKG_VERSION") }
        });
        if let Err(err) = transport
            .request("initialize", init_params, timeout_ms)
            .await
        {
            transport.shutdown().await;
            self.set_failed(name, err.to_string()).await;
            return Err(err);
        }
        let _ = transport
            .notify("notifications/initialized", json!({}))
            .await;

        let tools = match transport.request("tools/list", json!({}), timeout_ms).await {
            Ok(val) => parse_mcp_tools(&val),
            Err(_) => Vec::new(),
        };
        let resources = match transport
            .request("resources/list", json!({}), timeout_ms)
            .await
        {
            Ok(val) => parse_mcp_resources(&val),
            Err(_) => Vec::new(),
        };
        let resource_templates = match transport
            .request("resources/templates/list", json!({}), timeout_ms)
            .await
        {
            Ok(val) => parse_mcp_resource_templates(&val),
            Err(_) => Vec::new(),
        };

        let old_transport = {
            let mut guard = self.servers.lock().await;
            if let Some(entry) = guard.get_mut(name) {
                entry.status = McpStatus::Connected;
                entry.tools = tools;
                entry.resources = resources;
                entry.resource_templates = resource_templates;
                entry.transport.replace(transport)
            } else {
                Some(transport)
            }
        };
        if let Some(old) = old_transport {
            old.shutdown().await;
        }
        Ok(())
    }

    /// Disconnects a running MCP server without removing its configuration.
    pub async fn disconnect(&self, name: &str) -> ToolResult<()> {
        let old = {
            let mut guard = self.servers.lock().await;
            let entry = guard
                .get_mut(name)
                .ok_or_else(|| ToolError::McpNotFound(name.to_owned()))?;
            entry.status = McpStatus::Disabled;
            entry.tools.clear();
            entry.resources.clear();
            entry.resource_templates.clear();
            entry.transport.take()
        };
        if let Some(t) = old {
            t.shutdown().await;
        }
        Ok(())
    }

    /// Lists all configured MCP servers and their live status/tools/resources.
    pub async fn list_servers(&self) -> Vec<McpServerInfo> {
        let guard = self.servers.lock().await;
        guard
            .iter()
            .map(|(name, s)| McpServerInfo {
                name: name.clone(),
                config: s.config.clone(),
                status: s.status.clone(),
                tools: s.tools.clone(),
                resources: s.resources.clone(),
            })
            .collect()
    }

    /// Returns a flat catalog of resources across all connected MCP servers.
    pub async fn resource_catalog(&self) -> Vec<McpResourceCatalogEntry> {
        let guard = self.servers.lock().await;
        let mut out = Vec::new();
        for (server, entry) in guard.iter() {
            for res in &entry.resources {
                out.push(McpResourceCatalogEntry {
                    server: server.clone(),
                    resource: res.clone(),
                });
            }
        }
        out
    }

    /// Returns a flat catalog of URI resource templates across all connected MCP servers.
    pub async fn resource_template_catalog(&self) -> Vec<McpResourceTemplateCatalogEntry> {
        let guard = self.servers.lock().await;
        let mut out = Vec::new();
        for (server, entry) in guard.iter() {
            for tpl in &entry.resource_templates {
                out.push(McpResourceTemplateCatalogEntry {
                    server: server.clone(),
                    template: tpl.clone(),
                });
            }
        }
        out
    }

    /// Invokes one tool on a connected MCP server.
    pub async fn call_tool(
        &self,
        server_name: &str,
        tool_name: &str,
        arguments: Value,
    ) -> ToolResult<ToolOutput> {
        let (transport, timeout_ms) = {
            let guard = self.servers.lock().await;
            let entry = guard
                .get(server_name)
                .ok_or_else(|| ToolError::McpNotFound(server_name.to_owned()))?;
            let timeout = match &entry.config {
                McpServerConfig::Local { timeout, .. }
                | McpServerConfig::Remote { timeout, .. } => {
                    timeout.unwrap_or(DEFAULT_MCP_TIMEOUT_MS)
                }
            };
            let transport = match &entry.transport {
                Some(McpTransport::Stdio(c)) => McpTransport::Stdio(Arc::clone(c)),
                Some(McpTransport::Remote(c)) => McpTransport::Remote(Arc::clone(c)),
                None => {
                    return Err(ToolError::McpProtocol {
                        server: server_name.to_owned(),
                        message: "server is not connected".to_owned(),
                    });
                }
            };
            (transport, timeout)
        };

        let result = transport
            .request(
                "tools/call",
                json!({ "name": tool_name, "arguments": arguments }),
                timeout_ms,
            )
            .await?;

        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut content_blocks = Vec::new();
        if let Some(arr) = result.get("content").and_then(Value::as_array) {
            for item in arr {
                match item.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(text) = item.get("text").and_then(Value::as_str) {
                            content_blocks.push(ToolOutputContent::Text {
                                text: text.to_owned(),
                            });
                        }
                    }
                    Some("image") => {
                        if let Some(data) = item.get("data").and_then(Value::as_str) {
                            let mime = item
                                .get("mimeType")
                                .and_then(Value::as_str)
                                .unwrap_or("image/png")
                                .to_owned();
                            content_blocks.push(ToolOutputContent::Image {
                                mime,
                                data: data.to_owned(),
                            });
                        }
                    }
                    Some("audio") => {
                        if let Some(data) = item.get("data").and_then(Value::as_str) {
                            let mime = item
                                .get("mimeType")
                                .and_then(Value::as_str)
                                .unwrap_or("audio/mpeg")
                                .to_owned();
                            content_blocks.push(ToolOutputContent::File {
                                uri: format!("data:{mime};base64,{data}"),
                                mime,
                                name: None,
                            });
                        }
                    }
                    Some("resource") => {
                        if let Some(res) = item.get("resource") {
                            let uri = res
                                .get("uri")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned();
                            let mime = res
                                .get("mimeType")
                                .and_then(Value::as_str)
                                .unwrap_or("application/octet-stream")
                                .to_owned();
                            if let Some(text) = res.get("text").and_then(Value::as_str) {
                                content_blocks.push(ToolOutputContent::Text {
                                    text: text.to_owned(),
                                });
                            } else if let Some(blob) = res.get("blob").and_then(Value::as_str) {
                                content_blocks.push(ToolOutputContent::File {
                                    uri: format!("data:{mime};base64,{blob}"),
                                    mime,
                                    name: (!uri.is_empty()).then_some(uri),
                                });
                            } else if !uri.is_empty() {
                                content_blocks.push(ToolOutputContent::File {
                                    uri,
                                    mime,
                                    name: None,
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if content_blocks.is_empty() {
            content_blocks.push(ToolOutputContent::Text {
                text: serde_json::to_string_pretty(&result).unwrap_or_else(|_| "{}".to_owned()),
            });
        }
        if is_error {
            let err_msg = content_blocks
                .iter()
                .filter_map(|c| match c {
                    ToolOutputContent::Text { text } => Some(text.as_str()),
                    ToolOutputContent::File { .. } | ToolOutputContent::Image { .. } => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            return Err(ToolError::McpProtocol {
                server: server_name.to_owned(),
                message: err_msg,
            });
        }
        Ok(ToolOutput {
            content: content_blocks,
            metadata: Some(json!({ "mcpServer": server_name, "mcpTool": tool_name })),
            suspend_turn: false,
        })
    }

    /// Exports dynamic [`Tool`] adapters for every tool currently exposed by connected MCP servers.
    pub async fn export_tools(&self) -> Vec<Arc<dyn Tool>> {
        let guard = self.servers.lock().await;
        let mut out: Vec<Arc<dyn Tool>> = Vec::new();
        for (server, entry) in guard.iter() {
            if !matches!(entry.status, McpStatus::Connected) {
                continue;
            }
            for tool in &entry.tools {
                out.push(Arc::new(McpProxyTool {
                    exposed_name: format!(
                        "mcp_{}_{}",
                        sanitize_tool_segment(server),
                        sanitize_tool_segment(&tool.name)
                    ),
                    server_name: server.clone(),
                    remote_tool_name: tool.name.clone(),
                    description: tool
                        .description
                        .clone()
                        .unwrap_or_else(|| format!("MCP tool `{}` on `{server}`", tool.name)),
                    input_schema: tool.input_schema.clone(),
                    manager: self.clone(),
                }));
            }
        }
        out
    }

    /// Cleanly terminates all active MCP child processes on server shutdown.
    pub async fn shutdown_all(&self) {
        let transports: Vec<McpTransport> = {
            let mut guard = self.servers.lock().await;
            guard
                .values_mut()
                .filter_map(|s| {
                    s.status = McpStatus::Disabled;
                    s.transport.take()
                })
                .collect()
        };
        for t in transports {
            t.shutdown().await;
        }
    }

    async fn set_failed(&self, name: &str, error: String) {
        let mut guard = self.servers.lock().await;
        if let Some(entry) = guard.get_mut(name) {
            entry.status = McpStatus::Failed { error };
            entry.transport = None;
            entry.tools.clear();
            entry.resources.clear();
            entry.resource_templates.clear();
        }
    }
}

struct McpProxyTool {
    exposed_name: String,
    server_name: String,
    remote_tool_name: String,
    description: String,
    input_schema: Value,
    manager: McpManager,
}

#[async_trait]
impl Tool for McpProxyTool {
    fn name(&self) -> &str {
        &self.exposed_name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters_schema(&self) -> Value {
        self.input_schema.clone()
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let resource = format!("{}:{}", self.server_name, self.remote_tool_name);
        ctx.require_permission(
            "mcp",
            vec![resource.clone()],
            vec![resource],
            Some(json!({ "server": self.server_name, "tool": self.remote_tool_name })),
        )
        .await?;
        self.manager
            .call_tool(&self.server_name, &self.remote_tool_name, input)
            .await
    }
}

fn sanitize_tool_segment(raw: &str) -> String {
    raw.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn parse_mcp_tools(val: &Value) -> Vec<McpToolInfo> {
    val.get("tools")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    Some(McpToolInfo {
                        name: item.get("name")?.as_str()?.to_owned(),
                        description: item
                            .get("description")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned),
                        input_schema: item
                            .get("inputSchema")
                            .cloned()
                            .unwrap_or_else(|| json!({ "type": "object", "properties": {} })),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_mcp_resources(val: &Value) -> Vec<McpResourceInfo> {
    val.get("resources")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    Some(McpResourceInfo {
                        uri: item.get("uri")?.as_str()?.to_owned(),
                        name: item.get("name")?.as_str()?.to_owned(),
                        description: item
                            .get("description")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned),
                        mime_type: item
                            .get("mimeType")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_mcp_resource_templates(val: &Value) -> Vec<McpResourceTemplateInfo> {
    val.get("resourceTemplates")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    Some(McpResourceTemplateInfo {
                        uri_template: item.get("uriTemplate")?.as_str()?.to_owned(),
                        name: item.get("name")?.as_str()?.to_owned(),
                        description: item
                            .get("description")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned),
                        mime_type: item
                            .get("mimeType")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn collect_mcp_entries_from_doc(doc: &Value, out: &mut BTreeMap<String, McpServerConfig>) {
    for section in ["mcp", "mcpServers"] {
        let Some(map) = doc.get(section).and_then(Value::as_object) else {
            continue;
        };
        for (name, val) in map {
            if let Some(cfg) = parse_mcp_server_config_entry(val) {
                out.insert(name.clone(), cfg);
            }
        }
    }
}

fn parse_mcp_server_config_entry(val: &Value) -> Option<McpServerConfig> {
    if let Ok(direct) = serde_json::from_value::<McpServerConfig>(val.clone()) {
        return Some(direct);
    }
    let obj = val.as_object()?;
    let disabled = obj.get("disabled").and_then(Value::as_bool);
    let enabled = obj.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    let timeout = obj.get("timeout").and_then(|t| {
        t.as_u64().or_else(|| {
            t.as_object().and_then(|m| {
                ["execution", "catalog", "startup"]
                    .iter()
                    .filter_map(|k| m.get(*k).and_then(Value::as_u64))
                    .max()
            })
        })
    });
    if let Some(url) = obj
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let headers = obj
            .get("headers")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        return Some(McpServerConfig::Remote {
            url: url.to_owned(),
            headers,
            enabled,
            disabled,
            timeout,
        });
    }
    let mut command: Vec<String> = if let Some(arr) = obj.get("command").and_then(Value::as_array) {
        arr.iter()
            .filter_map(Value::as_str)
            .map(ToOwned::to_owned)
            .collect()
    } else {
        let cmd = obj
            .get("command")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())?;
        vec![cmd.to_owned()]
    };
    if let Some(args) = obj.get("args").and_then(Value::as_array) {
        for arg in args.iter().filter_map(Value::as_str) {
            command.push(arg.to_owned());
        }
    }
    if command.is_empty() {
        return None;
    }
    let environment = obj
        .get("environment")
        .or_else(|| obj.get("env"))
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    let cwd = obj
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    Some(McpServerConfig::Local {
        command,
        environment,
        cwd,
        enabled,
        disabled,
        timeout,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use axum::Router;
    use axum::extract::Json;
    use axum::routing::post;
    use tokio::net::TcpListener;

    use super::*;

    #[tokio::test]
    async fn connects_and_calls_remote_streamable_http_mcp_server() {
        let app = Router::new().route(
            "/mcp",
            post(|Json(body): Json<Value>| async move {
                let id = body.get("id").cloned().unwrap_or(Value::Null);
                let method = body
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let resp = match method {
                    "initialize" => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "protocolVersion": MCP_PROTOCOL_VERSION, "capabilities": {} }
                    }),
                    "tools/list" => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [{
                                "name": "echo",
                                "description": "Echoes text",
                                "inputSchema": { "type": "object", "properties": { "msg": { "type": "string" } } }
                            }]
                        }
                    }),
                    "resources/list" => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "resources": [{ "uri": "mem://doc1", "name": "Doc 1" }]
                        }
                    }),
                    "tools/call" => {
                        let msg = body["params"]["arguments"]["msg"]
                            .as_str()
                            .unwrap_or_default();
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "content": [{ "type": "text", "text": format!("echo:{msg}") }] }
                        })
                    }
                    _ => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                };
                ([("mcp-session-id", "sid-42")], axum::Json(resp))
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let manager = McpManager::new();
        manager
            .add_server(
                "demo".into(),
                McpServerConfig::Remote {
                    url: format!("http://{addr}/mcp"),
                    headers: BTreeMap::new(),
                    enabled: true,
                    disabled: None,
                    timeout: Some(5_000),
                },
            )
            .await
            .unwrap();

        let servers = manager.list_servers().await;
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].status, McpStatus::Connected);
        assert_eq!(servers[0].tools.len(), 1);
        assert_eq!(manager.resource_catalog().await.len(), 1);

        let out = manager
            .call_tool("demo", "echo", json!({ "msg": "rust" }))
            .await
            .unwrap();
        assert_eq!(out.as_combined_text(), "echo:rust");
        assert_eq!(manager.export_tools().await.len(), 1);
    }
}
