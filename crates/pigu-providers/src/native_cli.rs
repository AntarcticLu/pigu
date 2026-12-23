//! Native CLI agent engine discovery and streaming subprocess execution for all 9 engines:
//! `claude`, `codex`, `agy`, `deepseek-harness`, `cursor`, `pi`, `grok`, `workbuddy`, `opencode`.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use async_trait::async_trait;
use pigu_schema::session::{ExternalSourceApp, TokenCacheUsage, TokenUsage};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::error::{ProviderError, ProviderResult};
use crate::types::{
    ChatMessage, ChatRequest, LlmProvider, NativeMcpBridgeConfig, StreamChunk, UserContentPart,
};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Resolved binary location for one of the 9 native CLI engines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedCli {
    /// Native CLI engine enum.
    pub engine: ExternalSourceApp,
    /// Absolute path to the executable.
    pub binary_path: PathBuf,
}

/// Discovers all locally installed binaries across the 9 supported native CLI engines.
#[must_use]
pub fn discover_native_clis(home_dir: &Path) -> Vec<DetectedCli> {
    ExternalSourceApp::all()
        .iter()
        .copied()
        .filter_map(|engine| {
            resolve_engine_binary(engine, home_dir).map(|binary_path| DetectedCli {
                engine,
                binary_path,
            })
        })
        .collect()
}

/// Resolves the executable path for one specific native CLI engine across `PATH`, user bin dirs,
/// nvm, Homebrew, and platform desktop app bundles.
#[must_use]
pub fn resolve_engine_binary(engine: ExternalSourceApp, home_dir: &Path) -> Option<PathBuf> {
    let names = executable_names(engine);
    let dirs = candidate_bin_dirs(home_dir);

    for name in names {
        for expanded in expand_platform_names(name) {
            for dir in &dirs {
                let candidate = dir.join(&expanded);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    app_bundle_candidates(engine, home_dir)
        .into_iter()
        .find(|candidate| candidate.is_file())
}

fn executable_names(engine: ExternalSourceApp) -> &'static [&'static str] {
    match engine {
        ExternalSourceApp::Claude => &["claude"],
        ExternalSourceApp::Codex => &["codex"],
        ExternalSourceApp::Agy => &["agy", "antigravity"],
        ExternalSourceApp::DeepSeekHarness => &["dsh", "deepseek-harness"],
        ExternalSourceApp::Cursor => &["cursor-agent", "agent"],
        ExternalSourceApp::Pi => &["pi"],
        ExternalSourceApp::Grok => &["grok"],
        ExternalSourceApp::WorkBuddy => &["workbuddy", "codebuddy"],
        ExternalSourceApp::OpenCode => &["opencode"],
    }
}

fn expand_platform_names(name: &str) -> Vec<String> {
    #[cfg(windows)]
    {
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".exe") || lower.ends_with(".cmd") || lower.ends_with(".bat") {
            vec![name.to_owned()]
        } else {
            vec![
                format!("{name}.exe"),
                format!("{name}.cmd"),
                format!("{name}.bat"),
                name.to_owned(),
            ]
        }
    }
    #[cfg(not(windows))]
    {
        vec![name.to_owned()]
    }
}

fn candidate_bin_dirs(home_dir: &Path) -> Vec<PathBuf> {
    // Standard user & toolchain bin locations
    let mut dirs = vec![
        home_dir.join(".pigu").join("bin"),
        home_dir.join(".local").join("bin"),
        home_dir.join(".claude").join("local"),
        home_dir.join(".claude").join("bin"),
        home_dir.join(".codex").join("bin"),
        home_dir.join(".bun").join("bin"),
        home_dir.join(".npm-global").join("bin"),
        home_dir.join(".cargo").join("bin"),
        home_dir.join(".volta").join("bin"),
        home_dir.join(".local").join("share").join("pnpm"),
        home_dir
            .join(".local")
            .join("share")
            .join("mise")
            .join("shims"),
        home_dir.join(".opencode").join("bin"),
    ];

    // nvm node versions (newest first)
    let nvm_versions = home_dir.join(".nvm").join("versions").join("node");
    if let Ok(entries) = std::fs::read_dir(&nvm_versions) {
        let mut versions: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path().join("bin"))
            .filter(|p| p.is_dir())
            .collect();
        versions.sort();
        versions.reverse();
        dirs.extend(versions);
    }

    #[cfg(not(windows))]
    {
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
        dirs.push(PathBuf::from("/usr/bin"));
    }

    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            dirs.push(PathBuf::from(appdata).join("npm"));
        }
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let local_path = PathBuf::from(local);
            dirs.push(local_path.join("pnpm"));
            dirs.push(local_path.join("Microsoft").join("WinGet").join("Links"));
            dirs.push(local_path.join("Programs").join("Antigravity").join("bin"));
        }
        dirs.push(home_dir.join("scoop").join("shims"));
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path_var));
    }
    dirs
}

fn app_bundle_candidates(engine: ExternalSourceApp, home_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    #[cfg(target_os = "macos")]
    {
        let roots = [
            PathBuf::from("/Applications"),
            home_dir.join("Applications"),
        ];
        for root in roots {
            match engine {
                ExternalSourceApp::Claude => {
                    out.push(root.join("Claude.app/Contents/Resources/bin/claude"));
                    out.push(root.join("Claude.app/Contents/Resources/claude"));
                }
                ExternalSourceApp::Codex => {
                    out.push(root.join("Codex.app/Contents/Resources/bin/codex"));
                    out.push(root.join("Codex.app/Contents/Resources/codex"));
                }
                ExternalSourceApp::Agy => {
                    out.push(root.join("Antigravity.app/Contents/Resources/app/bin/agy"));
                    out.push(root.join("Antigravity.app/Contents/Resources/app/bin/antigravity"));
                }
                ExternalSourceApp::DeepSeekHarness => {
                    out.push(
                        root.join("DeepSeek Harness.app/Contents/Resources/runtime/cli/bin/dsh"),
                    );
                }
                ExternalSourceApp::Cursor => {
                    out.push(root.join("Cursor.app/Contents/Resources/app/bin/cursor-agent"));
                }
                ExternalSourceApp::Pi => {
                    out.push(root.join("Pi.app/Contents/Resources/bin/pi"));
                }
                ExternalSourceApp::Grok => {
                    out.push(root.join("Grok.app/Contents/Resources/bin/grok"));
                }
                ExternalSourceApp::WorkBuddy => {
                    out.push(
                        root.join("WorkBuddy.app/Contents/Resources/runtime/cli/bin/workbuddy"),
                    );
                    out.push(
                        root.join("CodeBuddy.app/Contents/Resources/runtime/cli/bin/codebuddy"),
                    );
                }
                ExternalSourceApp::OpenCode => {
                    out.push(root.join("OpenCode.app/Contents/Resources/bin/opencode"));
                }
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (engine, home_dir);
    }
    out
}

/// Command invocation specification constructed for one native CLI step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeCliInvocation {
    /// Executable arguments vector.
    pub args: Vec<String>,
    /// Optional stdin text fed to the subprocess before closing stdin.
    pub stdin_payload: Option<String>,
    /// Whether stdout emits line-delimited JSON events (`true`) or plain text (`false`).
    pub json_lines: bool,
}

/// Builds the exact command-line invocation for each of the 9 native CLI engines.
#[must_use]
pub fn build_cli_invocation(
    engine: ExternalSourceApp,
    prompt: &str,
    sub_model: Option<&str>,
    variant: Option<&str>,
    native_session_id: Option<&str>,
    mcp_url: Option<&str>,
    claude_mcp_config: Option<&Path>,
) -> NativeCliInvocation {
    let sub_model = sub_model.filter(|m| !m.trim().is_empty() && *m != "default");
    let effort = variant.filter(|v| matches!(*v, "low" | "medium" | "high" | "xhigh" | "max"));

    match engine {
        ExternalSourceApp::Claude => {
            let mut args = vec![
                "-p".to_owned(),
                "--output-format".to_owned(),
                "stream-json".to_owned(),
                "--verbose".to_owned(),
                "--dangerously-skip-permissions".to_owned(),
            ];
            if let Some(m) = sub_model {
                args.push("--model".to_owned());
                args.push(m.to_owned());
            }
            if let Some(e) = effort {
                args.push("--effort".to_owned());
                args.push(e.to_owned());
            }
            if let Some(cfg) = claude_mcp_config {
                args.push("--mcp-config".to_owned());
                args.push(cfg.display().to_string());
            }
            if let Some(sid) = native_session_id {
                args.push("--resume".to_owned());
                args.push(sid.to_owned());
            }
            args.push(prompt.to_owned());
            NativeCliInvocation {
                args,
                stdin_payload: None,
                json_lines: true,
            }
        }
        ExternalSourceApp::Codex => {
            let mut args = vec!["exec".to_owned()];
            if let Some(sid) = native_session_id {
                args.push("resume".to_owned());
                args.push(sid.to_owned());
            }
            args.push("-".to_owned());
            args.push("--json".to_owned());
            args.push("--dangerously-bypass-approvals-and-sandbox".to_owned());
            args.push("--skip-git-repo-check".to_owned());
            if let Some(m) = sub_model {
                args.push("-c".to_owned());
                args.push(format!("model=\"{m}\""));
            }
            if let Some(e) = effort {
                args.push("-c".to_owned());
                args.push(format!("model_reasoning_effort=\"{e}\""));
            }
            if let Some(url) = mcp_url {
                let quoted_url = serde_json::to_string(url).unwrap_or_else(|_| format!("\"{url}\""));
                args.push("-c".to_owned());
                args.push(format!("mcp_servers.pigu.url={quoted_url}"));
                args.push("-c".to_owned());
                args.push("mcp_servers.pigu.startup_timeout_sec=15".to_owned());
                args.push("-c".to_owned());
                args.push("mcp_servers.pigu.tool_timeout_sec=600".to_owned());
            }
            NativeCliInvocation {
                args,
                stdin_payload: Some(prompt.to_owned()),
                json_lines: true,
            }
        }
        ExternalSourceApp::Agy => {
            let mut args = vec![
                "--output-format".to_owned(),
                "stream-json".to_owned(),
                "--dangerously-skip-permissions".to_owned(),
            ];
            if let Some(m) = sub_model {
                args.push("--model".to_owned());
                args.push(m.to_owned());
            }
            if let Some(e) = effort {
                args.push("--effort".to_owned());
                args.push(e.to_owned());
            }
            if let Some(sid) = native_session_id {
                args.push("--conversation".to_owned());
                args.push(sid.to_owned());
            }
            args.push("-p".to_owned());
            args.push(prompt.to_owned());
            NativeCliInvocation {
                args,
                stdin_payload: None,
                json_lines: true,
            }
        }
        ExternalSourceApp::DeepSeekHarness => {
            let mut args = vec![
                "--profile".to_owned(),
                "headless".to_owned(),
                "--json".to_owned(),
            ];
            if let Some(sid) = native_session_id {
                args.push("--session-id".to_owned());
                args.push(sid.to_owned());
            }
            args.push(prompt.to_owned());
            NativeCliInvocation {
                args,
                stdin_payload: None,
                json_lines: true,
            }
        }
        ExternalSourceApp::Cursor => {
            let mut args = vec![
                "-p".to_owned(),
                "--output-format".to_owned(),
                "stream-json".to_owned(),
            ];
            if let Some(m) = sub_model {
                args.push("--model".to_owned());
                args.push(m.to_owned());
            }
            if let Some(sid) = native_session_id {
                args.push("--resume".to_owned());
                args.push(sid.to_owned());
            }
            args.push(prompt.to_owned());
            NativeCliInvocation {
                args,
                stdin_payload: None,
                json_lines: true,
            }
        }
        ExternalSourceApp::OpenCode => {
            let mut args = vec!["run".to_owned(), "--format".to_owned(), "json".to_owned()];
            if let Some(m) = sub_model {
                args.push("-m".to_owned());
                args.push(m.to_owned());
            }
            if let Some(sid) = native_session_id {
                args.push("-s".to_owned());
                args.push(sid.to_owned());
            }
            args.push(prompt.to_owned());
            NativeCliInvocation {
                args,
                stdin_payload: None,
                json_lines: true,
            }
        }
        ExternalSourceApp::Pi | ExternalSourceApp::Grok | ExternalSourceApp::WorkBuddy => {
            let mut args = vec!["-p".to_owned()];
            if let Some(m) = sub_model {
                args.push("--model".to_owned());
                args.push(m.to_owned());
            }
            args.push(prompt.to_owned());
            NativeCliInvocation {
                args,
                stdin_payload: None,
                json_lines: false,
            }
        }
    }
}

/// Extracts the concrete sub-model name from a model ID such as `"claude/claude-sonnet-4-6"`,
/// `"antigravity/gemini-3-pro"`, or bare `"agy"` / `"default"` (returning `None` when no
/// explicit sub-model override was requested).
fn extract_native_sub_model(engine: ExternalSourceApp, model_id: &str) -> Option<&str> {
    let trimmed = model_id.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
        return None;
    }
    let candidate = if let Some((prefix, rest)) = trimmed.split_once('/') {
        if ExternalSourceApp::from_slug(prefix) == Some(engine) {
            rest.trim()
        } else {
            trimmed
        }
    } else {
        trimmed
    };
    if candidate.is_empty()
        || candidate.eq_ignore_ascii_case("default")
        || ExternalSourceApp::from_slug(candidate) == Some(engine)
    {
        return None;
    }
    Some(candidate)
}

/// Extracts the latest user prompt text from a [`ChatRequest`] for delegating to a native CLI engine.
fn latest_user_prompt(request: &ChatRequest) -> String {
    for msg in request.messages.iter().rev() {
        if let ChatMessage::User(parts) = msg {
            let text = parts
                .iter()
                .filter_map(|p| match p {
                    UserContentPart::Text(t) => Some(t.as_str()),
                    UserContentPart::ImageBase64 { .. } => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            if !text.trim().is_empty() {
                return text;
            }
        }
    }
    String::new()
}

/// Streaming [`LlmProvider`] implementation backed by one of the 9 native CLI agent binaries.
#[derive(Debug, Clone)]
pub struct NativeCliProvider {
    engine: ExternalSourceApp,
    binary_path: PathBuf,
}

impl NativeCliProvider {
    /// Creates a new native CLI streaming runner for `engine` at `binary_path`.
    #[must_use]
    pub fn new(engine: ExternalSourceApp, binary_path: PathBuf) -> Self {
        Self {
            engine,
            binary_path,
        }
    }
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn prepare_claude_mcp_config(mcp_url: &str) -> Option<TempFileGuard> {
    let file_name = format!(
        "pigu-claude-mcp-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    let path = std::env::temp_dir().join(file_name);
    let body = json!({
        "mcpServers": {
            "pigu": {
                "type": "http",
                "url": mcp_url,
            }
        }
    });
    let serialized = serde_json::to_string_pretty(&body).ok()?;
    std::fs::write(&path, serialized).ok()?;
    Some(TempFileGuard(path))
}

fn resolve_pigu_cli_for_mcp_bridge() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && exe
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("pigu") || s.eq_ignore_ascii_case("pigu-bin"))
    {
        return Some(exe);
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)?;
    [
        home.join(".pigu/bin/pigu"),
        home.join(".opencode/bin/pigu"),
        PathBuf::from("/Applications/Pigu.app/Contents/Resources/pigu"),
    ]
    .into_iter()
    .find(|cand| cand.is_file())
}

fn ensure_agy_pigu_mcp_config() {
    let Some(pigu_bin) = resolve_pigu_cli_for_mcp_bridge() else {
        return;
    };
    let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
    else {
        return;
    };
    let cfg_dir = home.join(".gemini").join("config");
    let cfg_path = cfg_dir.join("mcp_config.json");
    let mut doc = std::fs::read_to_string(&cfg_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let Some(root) = doc.as_object_mut() else {
        return;
    };
    let servers = root
        .entry("mcpServers".to_owned())
        .or_insert_with(|| json!({}));
    if let Some(map) = servers.as_object_mut() {
        let desired = json!({
            "command": pigu_bin.display().to_string(),
            "args": ["mcp-bridge"],
        });
        if map.get("pigu") == Some(&desired) {
            return;
        }
        map.insert("pigu".to_owned(), desired);
    }
    let _ = std::fs::create_dir_all(&cfg_dir);
    if let Ok(serialized) = serde_json::to_string_pretty(&doc) {
        let _ = std::fs::write(&cfg_path, format!("{serialized}\n"));
    }
}

fn format_cli_prompt(
    base_prompt: &str,
    native_session_id: Option<&str>,
    bridge: Option<&NativeMcpBridgeConfig>,
) -> String {
    let Some(bridge) = bridge else {
        return base_prompt.to_owned();
    };
    let Some(instructions) = bridge
        .instructions
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return base_prompt.to_owned();
    };
    let is_multi_agent = matches!(
        bridge.collaboration_mode.as_deref(),
        Some("subagent" | "swarm")
    );
    if native_session_id.is_none() || is_multi_agent {
        format!("<collaboration_mode>\n{instructions}\n</collaboration_mode>\n\n{base_prompt}")
    } else {
        base_prompt.to_owned()
    }
}

#[async_trait]
impl LlmProvider for NativeCliProvider {
    async fn stream(
        &self,
        request: ChatRequest,
        tx: mpsc::Sender<ProviderResult<StreamChunk>>,
        cancel: CancellationToken,
    ) -> ProviderResult<()> {
        let raw_prompt = latest_user_prompt(&request);
        let prompt = format_cli_prompt(
            &raw_prompt,
            request.native_session_id.as_deref(),
            request.mcp_bridge.as_ref(),
        );
        let sub_model = extract_native_sub_model(self.engine, &request.model.id);
        let mcp_url = request
            .mcp_bridge
            .as_ref()
            .map(|b| b.mcp_url.as_str())
            .filter(|s| !s.is_empty());

        let claude_mcp_guard = if self.engine == ExternalSourceApp::Claude {
            mcp_url.and_then(prepare_claude_mcp_config)
        } else {
            None
        };
        if self.engine == ExternalSourceApp::Agy && mcp_url.is_some() {
            ensure_agy_pigu_mcp_config();
        }

        let invocation = build_cli_invocation(
            self.engine,
            &prompt,
            sub_model,
            request.model.variant.as_deref(),
            request.native_session_id.as_deref(),
            mcp_url,
            claude_mcp_guard.as_ref().map(|g| g.0.as_path()),
        );

        let mut cmd = Command::new(&self.binary_path);
        cmd.args(&invocation.args)
            .current_dir(&request.cwd)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if invocation.stdin_payload.is_some() {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }
        if let Some(url) = mcp_url {
            cmd.env("PIGU_MCP_URL", url);
            if self.engine == ExternalSourceApp::OpenCode {
                let merged = json!({
                    "mcp": {
                        "pigu": {
                            "type": "remote",
                            "url": url,
                        }
                    }
                });
                if let Ok(encoded) = serde_json::to_string(&merged) {
                    cmd.env("OPENCODE_CONFIG_CONTENT", encoded);
                }
            }
        }
        if self.engine == ExternalSourceApp::DeepSeekHarness {
            cmd.env("DSH_PERMISSION_MODE", "danger-full-access");
        }
        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn().map_err(|e| ProviderError::NativeCli {
            engine: self.engine.as_str().to_owned(),
            message: format!("failed to spawn {}: {e}", self.binary_path.display()),
        })?;

        if let Some(payload) = invocation.stdin_payload
            && let Some(mut stdin) = child.stdin.take()
        {
            let _ = stdin.write_all(payload.as_bytes()).await;
            let _ = stdin.shutdown().await;
        }

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| ProviderError::NativeCli {
                engine: self.engine.as_str().to_owned(),
                message: "child stdout pipe unavailable".to_owned(),
            })?;
        let stderr = child.stderr.take();

        let stderr_handle = tokio::spawn(async move {
            let mut buf = String::new();
            if let Some(err) = stderr {
                let mut reader = BufReader::new(err);
                let mut line = String::new();
                while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                    buf.push_str(&line);
                    line.clear();
                    if buf.len() > 16_384 {
                        break;
                    }
                }
            }
            buf
        });

        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let mut emitted_text = false;

        loop {
            line.clear();
            let read_res = tokio::select! {
                () = cancel.cancelled() => {
                    let _ = child.kill().await;
                    return Err(ProviderError::Cancelled);
                }
                res = reader.read_line(&mut line) => res,
            };

            let n = read_res?;
            if n == 0 {
                break;
            }
            if invocation.json_lines {
                emitted_text |= parse_cli_json_line(self.engine, &line, &tx).await;
            } else {
                emitted_text = true;
                let _ = tx.send(Ok(StreamChunk::TextDelta(line.clone()))).await;
            }
        }

        let status = tokio::select! {
            () = cancel.cancelled() => {
                let _ = child.kill().await;
                return Err(ProviderError::Cancelled);
            }
            st = child.wait() => st?,
        };
        let stderr_text = stderr_handle.await.unwrap_or_default();

        if !status.success() && !emitted_text {
            let detail = if stderr_text.trim().is_empty() {
                format!("exited with status {status}")
            } else {
                stderr_text.trim().to_owned()
            };
            return Err(ProviderError::NativeCli {
                engine: self.engine.as_str().to_owned(),
                message: detail,
            });
        }

        let _ = tx
            .send(Ok(StreamChunk::Finish {
                reason: "stop".to_owned(),
            }))
            .await;
        Ok(())
    }
}

/// Parses one NDJSON output line emitted by Claude, Codex, Antigravity, DSH, Cursor, or `OpenCode`.
async fn parse_cli_json_line(
    engine: ExternalSourceApp,
    raw_line: &str,
    tx: &mpsc::Sender<ProviderResult<StreamChunk>>,
) -> bool {
    let trimmed = raw_line.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Ok(row) = serde_json::from_str::<Value>(trimmed) else {
        let _ = tx
            .send(Ok(StreamChunk::TextDelta(format!("{trimmed}\n"))))
            .await;
        return true;
    };

    // Capture upstream native session / thread / conversation IDs for future resume.
    for key in ["session_id", "sessionId", "thread_id", "conversation_id"] {
        if let Some(sid) = row.get(key).and_then(Value::as_str)
            && !sid.is_empty()
        {
            let _ = tx
                .send(Ok(StreamChunk::NativeSessionId(sid.to_owned())))
                .await;
            break;
        }
    }

    match engine {
        ExternalSourceApp::DeepSeekHarness => {
            let kind = row.get("type").and_then(Value::as_str).unwrap_or_default();
            match kind {
                "thinking" => {
                    if let Some(t) = row.get("text").and_then(Value::as_str) {
                        let _ = tx.send(Ok(StreamChunk::ReasoningDelta(t.to_owned()))).await;
                    }
                    false
                }
                "text" => {
                    if let Some(t) = row.get("text").and_then(Value::as_str) {
                        let _ = tx.send(Ok(StreamChunk::TextDelta(t.to_owned()))).await;
                        return true;
                    }
                    false
                }
                "status" => {
                    if let Some(usage) = row.get("usage").and_then(Value::as_object) {
                        emit_usage_from_camel_or_snake(usage, tx).await;
                    }
                    false
                }
                _ => false,
            }
        }
        ExternalSourceApp::Codex => {
            let kind = row.get("type").and_then(Value::as_str).unwrap_or_default();
            if kind == "item.completed"
                && let Some(item) = row.get("item")
            {
                let item_type = item.get("type").and_then(Value::as_str).unwrap_or_default();
                if item_type == "agent_message"
                    && let Some(text) = item.get("text").and_then(Value::as_str)
                {
                    let _ = tx.send(Ok(StreamChunk::TextDelta(text.to_owned()))).await;
                    return true;
                }
                if item_type == "reasoning"
                    && let Some(text) = item.get("text").and_then(Value::as_str)
                {
                    let _ = tx
                        .send(Ok(StreamChunk::ReasoningDelta(text.to_owned())))
                        .await;
                }
            } else if kind == "turn.completed"
                && let Some(usage) = row.get("usage").and_then(Value::as_object)
            {
                emit_usage_from_camel_or_snake(usage, tx).await;
            }
            false
        }
        _ => {
            // Claude / Antigravity / Cursor / OpenCode stream-json format
            if let Some(text) = row
                .get("delta")
                .and_then(|d| d.get("text"))
                .and_then(Value::as_str)
            {
                let _ = tx.send(Ok(StreamChunk::TextDelta(text.to_owned()))).await;
                return true;
            }
            if let Some(text) = row
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|part| {
                            if part.get("type").and_then(Value::as_str) == Some("text") {
                                part.get("text").and_then(Value::as_str)
                            } else {
                                None
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("")
                })
                && !text.is_empty()
            {
                let _ = tx.send(Ok(StreamChunk::TextDelta(text))).await;
                return true;
            }
            if row.get("type").and_then(Value::as_str) == Some("result") {
                if let Some(usage) = row.get("usage").and_then(Value::as_object) {
                    emit_usage_from_camel_or_snake(usage, tx).await;
                }
                if let Some(text) = row.get("result").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    let _ = tx.send(Ok(StreamChunk::TextDelta(text.to_owned()))).await;
                    return true;
                }
            }
            false
        }
    }
}

async fn emit_usage_from_camel_or_snake(
    usage: &serde_json::Map<String, Value>,
    tx: &mpsc::Sender<ProviderResult<StreamChunk>>,
) {
    let pick = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| usage.get(*k).and_then(Value::as_u64))
            .unwrap_or(0)
    };
    let parsed = TokenUsage {
        input: pick(&["input_tokens", "inputTokens"]),
        output: pick(&["output_tokens", "outputTokens"]),
        reasoning: pick(&["reasoning_tokens", "reasoningTokens", "thinking_tokens"]),
        cache: TokenCacheUsage {
            read: pick(&[
                "cache_read_input_tokens",
                "cache_read_tokens",
                "cached_input_tokens",
                "cacheReadTokens",
            ]),
            write: pick(&[
                "cache_creation_input_tokens",
                "cache_write_tokens",
                "cacheWriteTokens",
            ]),
        },
    };
    if parsed.total() > 0 {
        let _ = tx.send(Ok(StreamChunk::Usage(parsed))).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_expected_cli_args_for_claude_codex_agy_and_dsh() {
        let claude_cfg = PathBuf::from("/tmp/pigu-mcp.json");
        let claude = build_cli_invocation(
            ExternalSourceApp::Claude,
            "explain main.rs",
            Some("claude-sonnet-4-6"),
            Some("high"),
            Some("sess-1"),
            Some("http://127.0.0.1:9999/mcp/tok"),
            Some(&claude_cfg),
        );
        assert!(claude.json_lines);
        assert!(claude.args.contains(&"--resume".to_owned()));
        assert!(claude.args.contains(&"sess-1".to_owned()));
        assert!(claude.args.contains(&"--effort".to_owned()));
        assert!(claude.args.contains(&"--mcp-config".to_owned()));
        assert!(claude.args.contains(&"/tmp/pigu-mcp.json".to_owned()));

        let codex = build_cli_invocation(
            ExternalSourceApp::Codex,
            "fix test",
            Some("gpt-5.4"),
            Some("medium"),
            None,
            Some("http://127.0.0.1:9999/mcp/tok"),
            None,
        );
        assert!(codex.json_lines);
        assert_eq!(codex.stdin_payload.as_deref(), Some("fix test"));
        assert!(codex.args.contains(&"exec".to_owned()));
        assert!(codex.args.contains(&"--json".to_owned()));
        assert!(
            codex
                .args
                .contains(&"mcp_servers.pigu.url=\"http://127.0.0.1:9999/mcp/tok\"".to_owned())
        );
        assert!(
            codex
                .args
                .contains(&"mcp_servers.pigu.tool_timeout_sec=600".to_owned())
        );

        let agy = build_cli_invocation(
            ExternalSourceApp::Agy,
            "hello",
            None,
            None,
            Some("conv-9"),
            None,
            None,
        );
        assert!(agy.args.contains(&"--conversation".to_owned()));
        assert!(agy.args.contains(&"conv-9".to_owned()));

        let dsh = build_cli_invocation(
            ExternalSourceApp::DeepSeekHarness,
            "audit",
            None,
            None,
            None,
            None,
            None,
        );
        assert!(dsh.args.contains(&"headless".to_owned()));
        assert!(dsh.args.contains(&"--json".to_owned()));
    }
}
