//! Native Rust VS Code Desktop Bridge client and Layer 1/Layer 2 UI assistive tools.
//!
//! Reads `~/.pigu/vscode-web-server/bridge.json`, strictly validates loopback-only origins,
//! provides IDE context snapshots (`/__pigu_bridge/state`), and executes UI RPC commands
//! (`/__pigu_bridge/rpc`) ONLY in top-level user sessions (never in delegated `SubAgent`/Team child sessions).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use crate::error::{ToolError, ToolResult};
use crate::traits::{Tool, ToolContext, ToolOutput, opt_str, req_str};

/// Parsed contents of `~/.pigu/vscode-web-server/bridge.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VsCodeBridgeConfig {
    /// Loopback HTTP origin (e.g. `http://127.0.0.1:41234`).
    pub origin: String,
    /// Shared bearer token authenticating bridge calls.
    pub token: String,
    /// Optional server identity discriminator for multi-device tabs.
    #[serde(rename = "serverID", default)]
    pub server_id: Option<String>,
}

/// Live IDE state snapshot returned by `/__pigu_bridge/state`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VsCodeStateResponse {
    /// Whether an embedded VS Code window is currently active for this workspace.
    #[serde(default)]
    pub active: bool,
    /// Raw state payload (activeFile, openTabs, diagnostics, terminals).
    #[serde(default)]
    pub state: Option<Value>,
}

/// Validates that `origin` resolves strictly to loopback (`127.0.0.1`, `localhost`, or `::1`).
#[must_use]
pub fn is_loopback_origin(origin: &str) -> bool {
    let Ok(parsed) = Url::parse(origin) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    matches!(
        parsed.host_str(),
        Some("127.0.0.1" | "localhost" | "::1" | "[::1]")
    )
}

/// Default path to Pigu Desktop's VS Code bridge discovery file (`~/.pigu/vscode-web-server/bridge.json`).
#[must_use]
pub fn default_bridge_config_path(home_dir: &Path) -> PathBuf {
    home_dir
        .join(".pigu")
        .join("vscode-web-server")
        .join("bridge.json")
}

/// Reads and validates the VS Code bridge configuration file, returning `None` if absent or non-loopback.
#[must_use]
pub fn read_bridge_config(config_path: &Path) -> Option<VsCodeBridgeConfig> {
    let raw = std::fs::read_to_string(config_path).ok()?;
    let cfg: VsCodeBridgeConfig = serde_json::from_str(&raw).ok()?;
    if cfg.token.trim().is_empty() || !is_loopback_origin(&cfg.origin) {
        return None;
    }
    Some(cfg)
}

/// Fetches the cached VS Code IDE state snapshot for `directory` from `/__pigu_bridge/state`.
pub async fn fetch_vscode_state(
    client: &reqwest::Client,
    config_path: &Path,
    directory: &str,
) -> Option<VsCodeStateResponse> {
    let cfg = read_bridge_config(config_path)?;
    let mut url = Url::parse(&cfg.origin).ok()?;
    url.set_path("/__pigu_bridge/state");
    url.query_pairs_mut().append_pair("folder", directory);

    let resp = client
        .get(url)
        .bearer_auth(&cfg.token)
        .timeout(Duration::from_secs(3))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<VsCodeStateResponse>().await.ok()
}

/// Sends one structured RPC command to `/__pigu_bridge/rpc`.
pub async fn call_vscode_rpc(
    client: &reqwest::Client,
    config_path: &Path,
    directory: &str,
    command: Value,
    auto_open: bool,
    timeout_ms: u64,
) -> ToolResult<Value> {
    let cfg = read_bridge_config(config_path).ok_or_else(|| {
        ToolError::Execution(
            "Pigu Desktop VS Code bridge is not available (bridge.json missing or non-loopback)."
                .to_owned(),
        )
    })?;
    let mut url = Url::parse(&cfg.origin)
        .map_err(|e| ToolError::Execution(format!("invalid bridge origin: {e}")))?;
    url.set_path("/__pigu_bridge/rpc");

    let mut body = serde_json::Map::new();
    body.insert("directory".to_owned(), Value::String(directory.to_owned()));
    body.insert("command".to_owned(), command);
    body.insert("autoOpen".to_owned(), Value::Bool(auto_open));
    body.insert("timeoutMs".to_owned(), Value::from(timeout_ms));
    if let Some(sid) = cfg.server_id {
        body.insert("serverID".to_owned(), Value::String(sid));
    }

    let resp = client
        .post(url)
        .bearer_auth(&cfg.token)
        .timeout(Duration::from_millis(timeout_ms.saturating_add(1_500)))
        .json(&Value::Object(body))
        .send()
        .await
        .map_err(|e| ToolError::Execution(format!("failed reaching VS Code bridge: {e}")))?;

    let status = resp.status();
    if !status.is_success() {
        return Err(ToolError::Execution(format!(
            "VS Code bridge returned HTTP {}",
            status.as_u16()
        )));
    }
    let decoded: Value = resp
        .json()
        .await
        .map_err(|e| ToolError::Execution(format!("malformed bridge JSON: {e}")))?;
    if decoded.get("ok").and_then(Value::as_bool) != Some(true) {
        let err = decoded
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("VS Code RPC rejected command");
        return Err(ToolError::Execution(err.to_owned()));
    }
    Ok(decoded.get("result").cloned().unwrap_or(Value::Null))
}

/// Formats a live VS Code IDE snapshot into a concise Layer 1 system context block.
#[must_use]
pub fn format_vscode_context(state: &Value, workspace_dir: &str) -> String {
    let mut lines = vec!["# Active VS Code Editor Context".to_owned()];

    if let Some(af) = state.get("activeFile").and_then(Value::as_object)
        && let Some(path) = af.get("path").and_then(Value::as_str)
    {
        let display = path
            .strip_prefix(workspace_dir)
            .unwrap_or(path)
            .trim_start_matches('/');
        let line = af.get("line").and_then(Value::as_u64).unwrap_or(1);
        let col = af.get("column").and_then(Value::as_u64).unwrap_or(1);
        lines.push(format!(
            "- Active file: `{display}` (line {line}, col {col})"
        ));
    }

    if let Some(tabs) = state.get("openTabs").and_then(Value::as_array)
        && !tabs.is_empty()
    {
        let shown: Vec<String> = tabs
            .iter()
            .take(12)
            .filter_map(Value::as_str)
            .map(|t| {
                format!(
                    "`{}`",
                    t.strip_prefix(workspace_dir)
                        .unwrap_or(t)
                        .trim_start_matches('/')
                )
            })
            .collect();
        if !shown.is_empty() {
            lines.push(format!("- Open tabs: {}", shown.join(", ")));
        }
    }

    if let Some(diags) = state.get("diagnostics").and_then(Value::as_array)
        && !diags.is_empty()
    {
        lines.push(format!("- Workspace diagnostics: {} item(s)", diags.len()));
    }

    lines.push(
        "- Use regular file/shell tools for routine work; only call `vscode_*` tools when showing code, diffs, or terminals visibly to the user."
            .to_owned(),
    );
    lines.join("\n")
}

async fn ensure_top_level_allowed(ctx: &ToolContext) -> ToolResult<PathBuf> {
    if !ctx.is_top_level_session {
        return Err(ToolError::PermissionDenied(
            "VS Code UI tools are only available in top-level sessions, not in SubAgent or Team Worker sessions."
                .to_owned(),
        ));
    }
    let dir = ctx.cwd.display().to_string();
    ctx.require_permission("vscode", vec![dir.clone()], vec![dir], None)
        .await?;
    Ok(default_bridge_config_path(&ctx.home_dir))
}

fn contains_unsafe_terminal_control_chars(cmd: &str) -> bool {
    cmd.bytes()
        .any(|b| (b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r')) || b == 0x7f)
}

/// Returns all 6 VS Code bridge UI tools.
#[must_use]
pub fn all_vscode_tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(VsCodeGetStateTool),
        Arc::new(VsCodeOpenFileTool),
        Arc::new(VsCodeOpenDiffTool),
        Arc::new(VsCodeSetSidebarTool),
        Arc::new(VsCodeSetTerminalTool),
        Arc::new(VsCodeRunInTerminalTool),
    ]
}

/// `vscode_get_state`: reads live VS Code active file, tabs, diagnostics, and terminals.
pub struct VsCodeGetStateTool;

#[async_trait]
impl Tool for VsCodeGetStateTool {
    fn name(&self) -> &'static str {
        "vscode_get_state"
    }

    fn description(&self) -> &'static str {
        "Read live state from Pigu Desktop's embedded VS Code editor (active file, cursor, selection, open tabs, diagnostics, terminals)."
    }

    fn parameters_schema(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }

    async fn execute(&self, _input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let cfg_path = ensure_top_level_allowed(ctx).await?;
        let dir = ctx.cwd.display().to_string();
        if let Ok(result) = call_vscode_rpc(
            &ctx.http_client,
            &cfg_path,
            &dir,
            json!({ "type": "getState" }),
            false,
            4_000,
        )
        .await
        {
            let text = serde_json::to_string_pretty(&result).unwrap_or_else(|_| "{}".to_owned());
            return Ok(ToolOutput::text_with_meta(text, result));
        }
        if let Some(cached) = fetch_vscode_state(&ctx.http_client, &cfg_path, &dir).await
            && cached.active
            && let Some(state) = cached.state
        {
            let text = serde_json::to_string_pretty(&state).unwrap_or_else(|_| "{}".to_owned());
            return Ok(ToolOutput::text_with_meta(text, state));
        }
        Ok(ToolOutput::text(
            "VS Code is not currently open for this workspace.",
        ))
    }
}

/// `vscode_open_file`: opens a file or notebook in Pigu's embedded VS Code editor.
pub struct VsCodeOpenFileTool;

#[async_trait]
impl Tool for VsCodeOpenFileTool {
    fn name(&self) -> &'static str {
        "vscode_open_file"
    }

    fn description(&self) -> &'static str {
        "Open a file in Pigu Desktop's embedded VS Code editor, optionally jumping to a line range or revealing it in the Explorer."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "line": { "type": "integer", "minimum": 1 },
                "endLine": { "type": "integer", "minimum": 1 },
                "reveal": { "type": "boolean" }
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let cfg_path = ensure_top_level_allowed(ctx).await?;
        let target = ctx.resolve_path(req_str(&input, "path")?);
        let mut cmd = serde_json::Map::new();
        cmd.insert("type".to_owned(), Value::String("openFile".to_owned()));
        cmd.insert(
            "path".to_owned(),
            Value::String(target.display().to_string()),
        );
        if let Some(line) = input.get("line").and_then(Value::as_u64) {
            cmd.insert("line".to_owned(), Value::from(line));
        }
        if let Some(end_line) = input.get("endLine").and_then(Value::as_u64) {
            cmd.insert("endLine".to_owned(), Value::from(end_line));
        }
        if let Some(reveal) = input.get("reveal").and_then(Value::as_bool) {
            cmd.insert("reveal".to_owned(), Value::Bool(reveal));
        }

        let dir = ctx.cwd.display().to_string();
        let res = call_vscode_rpc(
            &ctx.http_client,
            &cfg_path,
            &dir,
            Value::Object(cmd),
            true,
            26_000,
        )
        .await?;
        Ok(ToolOutput::text_with_meta(
            format!("Opened {} in VS Code.", target.display()),
            res,
        ))
    }
}

/// `vscode_open_diff`: opens a side-by-side Git or two-file diff tab in VS Code.
pub struct VsCodeOpenDiffTool;

#[async_trait]
impl Tool for VsCodeOpenDiffTool {
    fn name(&self) -> &'static str {
        "vscode_open_diff"
    }

    fn description(&self) -> &'static str {
        "Open a side-by-side Git diff (or compare two files) in Pigu's embedded VS Code."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "comparePath": { "type": "string" },
                "title": { "type": "string" }
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let cfg_path = ensure_top_level_allowed(ctx).await?;
        let target = ctx.resolve_path(req_str(&input, "path")?);
        let mut cmd = serde_json::Map::new();
        cmd.insert("type".to_owned(), Value::String("openDiff".to_owned()));
        cmd.insert(
            "path".to_owned(),
            Value::String(target.display().to_string()),
        );
        if let Some(cmp) = opt_str(&input, "comparePath") {
            cmd.insert(
                "comparePath".to_owned(),
                Value::String(ctx.resolve_path(cmp).display().to_string()),
            );
        }
        if let Some(title) = opt_str(&input, "title") {
            cmd.insert("title".to_owned(), Value::String(title.to_owned()));
        }

        let dir = ctx.cwd.display().to_string();
        let res = call_vscode_rpc(
            &ctx.http_client,
            &cfg_path,
            &dir,
            Value::Object(cmd),
            true,
            26_000,
        )
        .await?;
        Ok(ToolOutput::text_with_meta(
            format!("Opened diff for {} in VS Code.", target.display()),
            res,
        ))
    }
}

/// `vscode_set_sidebar`: expands or collapses VS Code's Explorer directory sidebar.
pub struct VsCodeSetSidebarTool;

#[async_trait]
impl Tool for VsCodeSetSidebarTool {
    fn name(&self) -> &'static str {
        "vscode_set_sidebar"
    }

    fn description(&self) -> &'static str {
        "Expand or collapse VS Code's Explorer sidebar, optionally revealing a file."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "visible": { "type": "boolean" },
                "revealPath": { "type": "string" }
            },
            "required": ["visible"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let cfg_path = ensure_top_level_allowed(ctx).await?;
        let visible = input
            .get("visible")
            .and_then(Value::as_bool)
            .ok_or_else(|| ToolError::InvalidInput("missing boolean `visible`".to_owned()))?;
        let mut cmd = serde_json::Map::new();
        cmd.insert("type".to_owned(), Value::String("setSidebar".to_owned()));
        cmd.insert("visible".to_owned(), Value::Bool(visible));
        if let Some(rp) = opt_str(&input, "revealPath") {
            cmd.insert(
                "revealPath".to_owned(),
                Value::String(ctx.resolve_path(rp).display().to_string()),
            );
        }

        let dir = ctx.cwd.display().to_string();
        let res = call_vscode_rpc(
            &ctx.http_client,
            &cfg_path,
            &dir,
            Value::Object(cmd),
            true,
            26_000,
        )
        .await?;
        Ok(ToolOutput::text_with_meta(
            if visible {
                "Expanded VS Code Explorer sidebar."
            } else {
                "Collapsed VS Code Explorer sidebar."
            },
            res,
        ))
    }
}

/// `vscode_set_terminal`: shows or hides VS Code's bottom integrated terminal panel.
pub struct VsCodeSetTerminalTool;

#[async_trait]
impl Tool for VsCodeSetTerminalTool {
    fn name(&self) -> &'static str {
        "vscode_set_terminal"
    }

    fn description(&self) -> &'static str {
        "Show or hide VS Code's bottom integrated terminal panel."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "visible": { "type": "boolean" }
            },
            "required": ["visible"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let cfg_path = ensure_top_level_allowed(ctx).await?;
        let visible = input
            .get("visible")
            .and_then(Value::as_bool)
            .ok_or_else(|| ToolError::InvalidInput("missing boolean `visible`".to_owned()))?;

        let dir = ctx.cwd.display().to_string();
        let res = call_vscode_rpc(
            &ctx.http_client,
            &cfg_path,
            &dir,
            json!({ "type": "setTerminal", "visible": visible }),
            true,
            26_000,
        )
        .await?;
        Ok(ToolOutput::text_with_meta(
            if visible {
                "Opened VS Code integrated terminal."
            } else {
                "Closed VS Code integrated terminal panel."
            },
            res,
        ))
    }
}

/// `vscode_run_in_terminal`: sends a shell command visibly into VS Code's integrated terminal (permission-gated).
pub struct VsCodeRunInTerminalTool;

#[async_trait]
impl Tool for VsCodeRunInTerminalTool {
    fn name(&self) -> &'static str {
        "vscode_run_in_terminal"
    }

    fn description(&self) -> &'static str {
        "Run a shell command visibly inside VS Code's bottom integrated terminal (requires shell permission)."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": { "type": "string" },
                "name": { "type": "string" },
                "cwd": { "type": "string" },
                "show": { "type": "boolean" }
            },
            "required": ["command"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let cfg_path = ensure_top_level_allowed(ctx).await?;
        let command = req_str(&input, "command")?.trim().to_owned();
        if contains_unsafe_terminal_control_chars(&command) {
            return Err(ToolError::InvalidInput(
                "command contains disallowed terminal control characters".to_owned(),
            ));
        }

        let target_cwd =
            opt_str(&input, "cwd").map_or_else(|| ctx.cwd.clone(), |p| ctx.resolve_path(p));

        ctx.require_permission(
            "shell",
            vec![command.clone()],
            vec![command.clone()],
            Some(json!({ "command": command, "vscodeTerminal": true })),
        )
        .await?;

        let mut cmd = serde_json::Map::new();
        cmd.insert("type".to_owned(), Value::String("runInTerminal".to_owned()));
        cmd.insert("command".to_owned(), Value::String(command.clone()));
        cmd.insert(
            "cwd".to_owned(),
            Value::String(target_cwd.display().to_string()),
        );
        if let Some(name) = opt_str(&input, "name") {
            cmd.insert("name".to_owned(), Value::String(name.to_owned()));
        }
        if let Some(show) = input.get("show").and_then(Value::as_bool) {
            cmd.insert("show".to_owned(), Value::Bool(show));
        }

        let dir = ctx.cwd.display().to_string();
        let res = call_vscode_rpc(
            &ctx.http_client,
            &cfg_path,
            &dir,
            Value::Object(cmd),
            true,
            26_000,
        )
        .await?;
        Ok(ToolOutput::text_with_meta(
            format!("Sent command to VS Code integrated terminal: `{command}`"),
            res,
        ))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use axum::Router;
    use axum::routing::{get, post};
    use tempfile::TempDir;
    use tokio::net::TcpListener;

    use super::*;

    #[tokio::test]
    async fn validates_loopback_origin_and_roundtrips_bridge_rpc() {
        assert!(is_loopback_origin("http://127.0.0.1:41234"));
        assert!(is_loopback_origin("http://localhost:9999"));
        assert!(!is_loopback_origin("https://evil.example.com"));

        let app = Router::new()
            .route(
                "/__pigu_bridge/state",
                get(|| async {
                    axum::Json(json!({
                        "active": true,
                        "state": { "activeFile": { "path": "/repo/src/main.rs", "line": 42, "column": 1 } }
                    }))
                }),
            )
            .route(
                "/__pigu_bridge/rpc",
                post(|| async { axum::Json(json!({ "ok": true, "result": { "opened": true } })) }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = TempDir::new().unwrap();
        let cfg_path = dir.path().join("bridge.json");
        std::fs::write(
            &cfg_path,
            serde_json::to_string(&VsCodeBridgeConfig {
                origin: format!("http://{addr}"),
                token: "tok-123".into(),
                server_id: None,
            })
            .unwrap(),
        )
        .unwrap();

        let client = reqwest::Client::new();
        let state = fetch_vscode_state(&client, &cfg_path, "/repo")
            .await
            .unwrap();
        assert!(state.active);
        let ctx_text = format_vscode_context(state.state.as_ref().unwrap(), "/repo");
        assert!(ctx_text.contains("src/main.rs"));

        let rpc = call_vscode_rpc(
            &client,
            &cfg_path,
            "/repo",
            json!({ "type": "openFile", "path": "/repo/src/main.rs" }),
            true,
            5_000,
        )
        .await
        .unwrap();
        assert_eq!(rpc["opened"], true);
    }
}
