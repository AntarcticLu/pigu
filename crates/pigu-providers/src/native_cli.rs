//! Native CLI agent engine discovery and streaming subprocess execution for all 9 engines:
//! `claude`, `codex`, `agy`, `deepseek-harness`, `cursor`, `pi`, `grok`, `workbuddy`, `opencode`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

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

const CLI_INLINE_PROMPT_MAX_BYTES: usize = 16_384;
const NATIVE_COMPACT_TIMEOUT: Duration = Duration::from_secs(180);
const CODEX_COMPACT_TIMEOUT: Duration = Duration::from_secs(150);

/// Result produced by a vendor-native context compaction (`agy`, `claude`, or `codex`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeCompactionResult {
    /// Human-readable compaction summary recorded in Pigu's session timeline.
    pub summary: String,
    /// Optional token usage reported by the native CLI compaction step.
    pub tokens: Option<TokenUsage>,
}

/// Returns whether `engine` natively handles slash command `command` (such as `compact`, `init`,
/// `review`, `goal`, or `plan`) rather than falling back to Pigu's generic implementation.
#[must_use]
pub fn supports_native_slash_command(
    engine: ExternalSourceApp,
    command: &str,
    home_dir: &Path,
    project_dir: Option<&Path>,
) -> bool {
    match command
        .trim()
        .trim_start_matches('/')
        .to_ascii_lowercase()
        .as_str()
    {
        "compact" => matches!(
            engine,
            ExternalSourceApp::Agy | ExternalSourceApp::Claude | ExternalSourceApp::Codex
        ),
        "init" => matches!(
            engine,
            ExternalSourceApp::Claude | ExternalSourceApp::OpenCode
        ),
        "goal" | "plan" => matches!(engine, ExternalSourceApp::Agy | ExternalSourceApp::Claude),
        "review" => match engine {
            ExternalSourceApp::Claude | ExternalSourceApp::Codex | ExternalSourceApp::OpenCode => {
                true
            }
            ExternalSourceApp::Agy => {
                let mut candidates = vec![
                    home_dir
                        .join(".gemini")
                        .join("antigravity")
                        .join("skills")
                        .join("review")
                        .join("SKILL.md"),
                    home_dir
                        .join(".gemini")
                        .join("antigravity-cli")
                        .join("skills")
                        .join("review")
                        .join("SKILL.md"),
                ];
                if let Some(dir) = project_dir {
                    candidates.push(
                        dir.join(".agents")
                            .join("skills")
                            .join("review")
                            .join("SKILL.md"),
                    );
                    candidates.push(
                        dir.join(".claude")
                            .join("skills")
                            .join("review")
                            .join("SKILL.md"),
                    );
                }
                candidates.iter().any(|p| p.is_file())
            }
            _ => false,
        },
        _ => false,
    }
}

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
            let use_stdin = prompt.len() > CLI_INLINE_PROMPT_MAX_BYTES;
            let mut args = vec!["-p".to_owned()];
            if use_stdin {
                args.push("--input-format".to_owned());
                args.push("text".to_owned());
            }
            args.extend([
                "--output-format".to_owned(),
                "stream-json".to_owned(),
                "--verbose".to_owned(),
                "--include-partial-messages".to_owned(),
                "--dangerously-skip-permissions".to_owned(),
            ]);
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
            if use_stdin {
                NativeCliInvocation {
                    args,
                    stdin_payload: Some(prompt.to_owned()),
                    json_lines: true,
                }
            } else {
                args.push("--".to_owned());
                args.push(prompt.to_owned());
                NativeCliInvocation {
                    args,
                    stdin_payload: None,
                    json_lines: true,
                }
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
                let quoted_url =
                    serde_json::to_string(url).unwrap_or_else(|_| format!("\"{url}\""));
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
            let use_stdin = prompt.len() > CLI_INLINE_PROMPT_MAX_BYTES;
            let mut args = Vec::new();
            if use_stdin {
                args.push("--input-format".to_owned());
                args.push("stream-json".to_owned());
            }
            args.extend([
                "--output-format".to_owned(),
                "stream-json".to_owned(),
                "--dangerously-skip-permissions".to_owned(),
            ]);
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
            if use_stdin {
                let payload = json!({
                    "event": "user",
                    "message": { "content": prompt },
                });
                let line = format!("{payload}\n");
                NativeCliInvocation {
                    args,
                    stdin_payload: Some(line),
                    json_lines: true,
                }
            } else {
                args.push("-p".to_owned());
                args.push(prompt.to_owned());
                NativeCliInvocation {
                    args,
                    stdin_payload: None,
                    json_lines: true,
                }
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
        let mut parse_state = CliStreamParseState::default();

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
                parse_cli_json_line(self.engine, &line, &mut parse_state, &tx).await;
            } else {
                if !line.trim().is_empty() {
                    parse_state.emitted_text = true;
                }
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

        if (!status.success() || parse_state.had_error) && !parse_state.emitted_text {
            let detail = if let Some(err) = parse_state.error_message {
                err
            } else if stderr_text.trim().is_empty() {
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

#[derive(Default)]
struct CliStreamParseState {
    emitted_text: bool,
    had_error: bool,
    error_message: Option<String>,
    streamed_message_ids: HashSet<String>,
}

/// Parses one NDJSON output line emitted by Claude, Codex, Antigravity, DSH, Cursor, or `OpenCode`.
async fn parse_cli_json_line(
    engine: ExternalSourceApp,
    raw_line: &str,
    state: &mut CliStreamParseState,
    tx: &mpsc::Sender<ProviderResult<StreamChunk>>,
) {
    let trimmed = raw_line.trim();
    if trimmed.is_empty() {
        return;
    }
    let Ok(row) = serde_json::from_str::<Value>(trimmed) else {
        state.emitted_text = true;
        let _ = tx
            .send(Ok(StreamChunk::TextDelta(format!("{trimmed}\n"))))
            .await;
        return;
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
                }
                "text" => {
                    if let Some(t) = row.get("text").and_then(Value::as_str) {
                        if !t.trim().is_empty() {
                            state.emitted_text = true;
                        }
                        let _ = tx.send(Ok(StreamChunk::TextDelta(t.to_owned()))).await;
                    }
                }
                "status" => {
                    if let Some(usage) = row.get("usage").and_then(Value::as_object) {
                        emit_usage_from_camel_or_snake(usage, tx).await;
                    }
                }
                _ => {}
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
                    if !text.trim().is_empty() {
                        state.emitted_text = true;
                    }
                    let _ = tx.send(Ok(StreamChunk::TextDelta(text.to_owned()))).await;
                } else if item_type == "reasoning"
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
            } else if kind == "event_msg"
                && let Some(payload) = row.get("payload")
                && payload.get("type").and_then(Value::as_str) == Some("token_count")
                && let Some(usage) = payload
                    .get("info")
                    .and_then(|i| i.get("last_token_usage"))
                    .and_then(Value::as_object)
            {
                emit_usage_from_camel_or_snake(usage, tx).await;
            }
        }
        ExternalSourceApp::Agy => {
            parse_agy_json_line(&row, state, tx).await;
        }
        _ => {
            parse_claude_or_generic_json_line(engine, &row, state, tx).await;
        }
    }
}

async fn parse_agy_json_line(
    row: &Value,
    state: &mut CliStreamParseState,
    tx: &mpsc::Sender<ProviderResult<StreamChunk>>,
) {
    let event_kind = row.get("event").and_then(Value::as_str).unwrap_or_default();
    match event_kind {
        "init" => {
            if let Some(sid) = row
                .get("init")
                .and_then(|i| i.get("conversation_id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let _ = tx
                    .send(Ok(StreamChunk::NativeSessionId(sid.to_owned())))
                    .await;
            }
        }
        "step_update" => {
            let Some(step) = row.get("step_update") else {
                return;
            };
            if let Some(sid) = step
                .get("conversation_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let _ = tx
                    .send(Ok(StreamChunk::NativeSessionId(sid.to_owned())))
                    .await;
            }
            if let Some(usage) = step.get("usage").and_then(Value::as_object) {
                emit_usage_from_camel_or_snake(usage, tx).await;
            }
            if step.get("step_type").and_then(Value::as_str) == Some("tool")
                && step.get("state").and_then(Value::as_str) == Some("ACTIVE")
                && let Some(tool_name) = step
                    .get("tool_name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            {
                let _ = tx
                    .send(Ok(StreamChunk::ReasoningDelta(format!(
                        "\n[Antigravity 原生工具: {tool_name}]\n"
                    ))))
                    .await;
                return;
            }
            if let Some(thinking) = step
                .get("thinking_delta")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let _ = tx
                    .send(Ok(StreamChunk::ReasoningDelta(thinking.to_owned())))
                    .await;
            }
            if let Some(text) = step
                .get("text_delta")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                if !text.trim().is_empty() {
                    state.emitted_text = true;
                }
                let _ = tx.send(Ok(StreamChunk::TextDelta(text.to_owned()))).await;
            }
        }
        "result" => {
            let Some(res) = row.get("result") else {
                return;
            };
            if let Some(sid) = res
                .get("conversation_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let _ = tx
                    .send(Ok(StreamChunk::NativeSessionId(sid.to_owned())))
                    .await;
            }
            if let Some(usage) = res.get("usage").and_then(Value::as_object) {
                emit_usage_from_camel_or_snake(usage, tx).await;
            }
            let err_str = res
                .get("error")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if res.get("status").and_then(Value::as_str) == Some("ERROR") || err_str.is_some() {
                state.had_error = true;
                if let Some(err) = err_str {
                    state.error_message = Some(err.to_owned());
                }
            }
            if !state.emitted_text
                && let Some(response) = res
                    .get("response")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
            {
                state.emitted_text = true;
                let _ = tx
                    .send(Ok(StreamChunk::TextDelta(response.to_owned())))
                    .await;
            }
        }
        _ => {
            parse_claude_or_generic_json_line(ExternalSourceApp::Agy, row, state, tx).await;
        }
    }
}

async fn parse_claude_or_generic_json_line(
    engine: ExternalSourceApp,
    row: &Value,
    state: &mut CliStreamParseState,
    tx: &mpsc::Sender<ProviderResult<StreamChunk>>,
) {
    let row_type = row.get("type").and_then(Value::as_str).unwrap_or_default();

    // Claude `--include-partial-messages` `stream_event` wrapper
    if row_type == "stream_event"
        && row.get("parent_tool_use_id").is_none_or(Value::is_null)
        && let Some(event) = row.get("event")
    {
        let ev_type = event
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match ev_type {
            "message_start" => {
                if let Some(msg) = event.get("message") {
                    if let Some(mid) = msg
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        state.streamed_message_ids.insert(mid.to_owned());
                    }
                    if let Some(usage) = msg.get("usage").and_then(Value::as_object) {
                        emit_usage_from_camel_or_snake(usage, tx).await;
                    }
                }
            }
            "message_delta" => {
                if let Some(usage) = event.get("usage").and_then(Value::as_object) {
                    emit_usage_from_camel_or_snake(usage, tx).await;
                }
            }
            "content_block_start" => {
                if let Some(block) = event.get("content_block") {
                    let btype = block
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if btype == "thinking"
                        && let Some(thinking) = block
                            .get("thinking")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                    {
                        let _ = tx
                            .send(Ok(StreamChunk::ReasoningDelta(thinking.to_owned())))
                            .await;
                    } else if btype == "text"
                        && let Some(text) = block
                            .get("text")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                    {
                        if !text.trim().is_empty() {
                            state.emitted_text = true;
                        }
                        let _ = tx.send(Ok(StreamChunk::TextDelta(text.to_owned()))).await;
                    }
                }
            }
            "content_block_delta" => {
                if let Some(delta) = event.get("delta") {
                    let dtype = delta
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if dtype == "thinking_delta"
                        && let Some(thinking) = delta
                            .get("thinking")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                    {
                        let _ = tx
                            .send(Ok(StreamChunk::ReasoningDelta(thinking.to_owned())))
                            .await;
                    } else if dtype == "text_delta"
                        && let Some(text) = delta
                            .get("text")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                    {
                        if !text.trim().is_empty() {
                            state.emitted_text = true;
                        }
                        let _ = tx.send(Ok(StreamChunk::TextDelta(text.to_owned()))).await;
                    }
                }
            }
            _ => {}
        }
        return;
    }

    // OpenCode `run --format json` text part event
    if engine == ExternalSourceApp::OpenCode
        && row_type == "text"
        && let Some(text) = row
            .get("part")
            .and_then(|p| p.get("text"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    {
        if !text.trim().is_empty() {
            state.emitted_text = true;
        }
        let _ = tx.send(Ok(StreamChunk::TextDelta(text.to_owned()))).await;
        return;
    }

    // Generic delta fallback
    if let Some(text) = row
        .get("delta")
        .and_then(|d| d.get("text"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        if !text.trim().is_empty() {
            state.emitted_text = true;
        }
        let _ = tx.send(Ok(StreamChunk::TextDelta(text.to_owned()))).await;
        return;
    }

    // Claude / Cursor `assistant` message block
    if let Some(msg) = row.get("message") {
        if row.get("parent_tool_use_id").is_none_or(Value::is_null)
            && let Some(usage) = msg.get("usage").and_then(Value::as_object)
        {
            emit_usage_from_camel_or_snake(usage, tx).await;
        }
        let msg_id = msg.get("id").and_then(Value::as_str).unwrap_or_default();
        let already_streamed = !msg_id.is_empty() && state.streamed_message_ids.contains(msg_id);
        if let Some(arr) = msg.get("content").and_then(Value::as_array) {
            for part in arr {
                let ptype = part.get("type").and_then(Value::as_str).unwrap_or_default();
                if ptype == "tool_use"
                    && let Some(name) = part
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                {
                    let _ = tx
                        .send(Ok(StreamChunk::ReasoningDelta(format!(
                            "\n[{} 原生工具: {name}]\n",
                            engine.display_label()
                        ))))
                        .await;
                    continue;
                }
                if already_streamed {
                    continue;
                }
                if ptype == "thinking"
                    && let Some(thinking) = part
                        .get("thinking")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                {
                    let _ = tx
                        .send(Ok(StreamChunk::ReasoningDelta(thinking.to_owned())))
                        .await;
                } else if ptype == "text"
                    && let Some(text) = part
                        .get("text")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                {
                    if !text.trim().is_empty() {
                        state.emitted_text = true;
                    }
                    let _ = tx.send(Ok(StreamChunk::TextDelta(text.to_owned()))).await;
                }
            }
            return;
        }
    }

    if row_type == "result" {
        if row.get("is_error").and_then(Value::as_bool) == Some(true) {
            state.had_error = true;
            if let Some(err) = row
                .get("result")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                state.error_message = Some(err.to_owned());
            }
        }
        if let Some(usage) = row.get("usage").and_then(Value::as_object) {
            emit_usage_from_camel_or_snake(usage, tx).await;
        }
        if !state.emitted_text
            && let Some(text) = row
                .get("result")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        {
            state.emitted_text = true;
            let _ = tx.send(Ok(StreamChunk::TextDelta(text.to_owned()))).await;
        }
    }
}

/// Runs a vendor-native context compaction for `engine` (`Antigravity`, `Claude Code`, or `Codex`)
/// targeting an existing upstream `native_session_id`.
///
/// Returns `Ok(Some(...))` when native compaction succeeded, `Ok(None)` when the engine does not
/// support native compaction or the native attempt did not complete (allowing the caller to fall
/// back to Pigu's generic LLM handoff summary), or `Err(ProviderError::Cancelled)` on user cancel.
pub async fn run_native_compact(
    engine: ExternalSourceApp,
    binary_path: &Path,
    cwd: &Path,
    home_dir: &Path,
    native_session_id: &str,
    model_id: &str,
    cancel: CancellationToken,
) -> ProviderResult<Option<NativeCompactionResult>> {
    let sid = native_session_id.trim();
    if sid.is_empty() {
        return Ok(None);
    }
    let sub_model = extract_native_sub_model(engine, model_id);
    match engine {
        ExternalSourceApp::Agy => {
            run_agy_native_compact(binary_path, cwd, home_dir, sid, sub_model, cancel).await
        }
        ExternalSourceApp::Claude => {
            run_claude_native_compact(binary_path, cwd, home_dir, sid, sub_model, cancel).await
        }
        ExternalSourceApp::Codex => {
            run_codex_native_compact(binary_path, cwd, sid, sub_model, cancel).await
        }
        _ => Ok(None),
    }
}

fn find_agy_transcript_path(home_dir: &Path, session_id: &str) -> Option<PathBuf> {
    let roots = [
        home_dir
            .join(".gemini")
            .join("antigravity-cli")
            .join("brain"),
        home_dir.join(".gemini").join("antigravity").join("brain"),
    ];
    for root in roots {
        let candidate = root
            .join(session_id)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn extract_agy_latest_checkpoint_summary_from_str(raw: &str) -> Option<String> {
    for line in raw.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if row.get("type").and_then(Value::as_str) != Some("CHECKPOINT") {
            continue;
        }
        let Some(content) = row
            .get("content")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if let Some(start) = content.find("<summary>")
            && let Some(end) = content[start + "<summary>".len()..].find("</summary>")
        {
            let inner = content[start + "<summary>".len()..start + "<summary>".len() + end].trim();
            if !inner.is_empty() {
                return Some(inner.to_owned());
            }
        }
        return Some(content.to_owned());
    }
    None
}

async fn read_agy_latest_checkpoint(home_dir: &Path, session_id: &str) -> Option<String> {
    let home = home_dir.to_path_buf();
    let sid = session_id.to_owned();
    tokio::task::spawn_blocking(move || {
        let path = find_agy_transcript_path(&home, &sid)?;
        let raw = std::fs::read_to_string(path).ok()?;
        extract_agy_latest_checkpoint_summary_from_str(&raw)
    })
    .await
    .ok()
    .flatten()
}

async fn run_agy_native_compact(
    binary_path: &Path,
    cwd: &Path,
    home_dir: &Path,
    session_id: &str,
    sub_model: Option<&str>,
    cancel: CancellationToken,
) -> ProviderResult<Option<NativeCompactionResult>> {
    let prev_summary = read_agy_latest_checkpoint(home_dir, session_id).await;

    let mut args = vec![
        "--output-format".to_owned(),
        "stream-json".to_owned(),
        "--dangerously-skip-permissions".to_owned(),
    ];
    if let Some(m) = sub_model {
        args.push("--model".to_owned());
        args.push(m.to_owned());
    }
    args.push("--conversation".to_owned());
    args.push(session_id.to_owned());
    args.push("-p".to_owned());
    args.push("/compact".to_owned());

    let mut cmd = Command::new(binary_path);
    cmd.args(&args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let Ok(mut child) = cmd.spawn() else {
        return Ok(None);
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        return Ok(None);
    };

    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let mut checkpoint_done = false;
    let mut result_succeeded = false;
    let mut result_failed = false;
    let mut usage = TokenUsage::default();

    let deadline = tokio::time::Instant::now() + NATIVE_COMPACT_TIMEOUT;
    loop {
        line.clear();
        let read_res = tokio::select! {
            () = cancel.cancelled() => {
                let _ = child.kill().await;
                return Err(ProviderError::Cancelled);
            }
            () = tokio::time::sleep_until(deadline) => {
                let _ = child.kill().await;
                return Ok(None);
            }
            res = reader.read_line(&mut line) => res,
        };
        let Ok(n) = read_res else {
            break;
        };
        if n == 0 {
            break;
        }
        let Ok(row) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        match row.get("event").and_then(Value::as_str).unwrap_or_default() {
            "step_update" => {
                if let Some(step) = row.get("step_update")
                    && step.get("step_type").and_then(Value::as_str) == Some("checkpoint")
                    && step.get("state").and_then(Value::as_str) == Some("DONE")
                {
                    checkpoint_done = true;
                    if let Some(u) = step.get("usage").and_then(Value::as_object) {
                        usage = parse_usage_map(u);
                    }
                }
            }
            "result" => {
                if let Some(res) = row.get("result") {
                    if res.get("status").and_then(Value::as_str) == Some("ERROR")
                        || res.get("error").and_then(Value::as_str).is_some()
                    {
                        result_failed = true;
                    }
                    if res.get("status").and_then(Value::as_str) == Some("SUCCESS") {
                        result_succeeded = true;
                    }
                    if usage.total() == 0
                        && let Some(u) = res.get("usage").and_then(Value::as_object)
                    {
                        usage = parse_usage_map(u);
                    }
                }
            }
            _ => {}
        }
    }

    let status = tokio::select! {
        () = cancel.cancelled() => {
            let _ = child.kill().await;
            return Err(ProviderError::Cancelled);
        }
        () = tokio::time::sleep_until(deadline) => {
            let _ = child.kill().await;
            return Ok(None);
        }
        st = child.wait() => st.ok(),
    };

    if !status.is_some_and(|s| s.success()) || result_failed {
        return Ok(None);
    }

    let extracted = read_agy_latest_checkpoint(home_dir, session_id).await;
    let wrote_new_checkpoint = extracted.as_deref().is_some() && extracted != prev_summary;
    if !(checkpoint_done || (result_succeeded && wrote_new_checkpoint)) {
        return Ok(None);
    }

    let summary = extracted
        .unwrap_or_else(|| format!("[Antigravity 原生上下文压缩已完成 · 会话 {session_id}]"));
    Ok(Some(NativeCompactionResult {
        summary,
        tokens: (usage.total() > 0).then_some(usage),
    }))
}

fn find_claude_session_file(home_dir: &Path, session_id: &str) -> Option<PathBuf> {
    let claude_root = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map_or_else(|| home_dir.join(".claude"), PathBuf::from);
    let projects_root = claude_root.join("projects");
    let entries = std::fs::read_dir(&projects_root).ok()?;
    let target = format!("{session_id}.jsonl");
    for entry in entries.flatten() {
        let candidate = entry.path().join(&target);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn extract_claude_latest_compact_summary_from_str(raw: &str) -> Option<String> {
    let rows: Vec<Value> = raw
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            (!trimmed.is_empty())
                .then(|| serde_json::from_str::<Value>(trimmed).ok())
                .flatten()
        })
        .collect();
    let boundary_idx = rows.iter().rposition(|row| {
        row.get("type").and_then(Value::as_str) == Some("system")
            && row.get("subtype").and_then(Value::as_str) == Some("compact_boundary")
    })?;
    for row in rows.iter().skip(boundary_idx + 1) {
        let Some(content) = row.get("message").and_then(|m| m.get("content")) else {
            continue;
        };
        if let Some(s) = content.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            return Some(s.to_owned());
        }
        if let Some(arr) = content.as_array() {
            let joined = arr
                .iter()
                .filter_map(|part| {
                    part.get("text")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .collect::<Vec<_>>()
                .join("\n\n");
            if !joined.is_empty() {
                return Some(joined);
            }
        }
    }
    None
}

async fn run_claude_native_compact(
    binary_path: &Path,
    cwd: &Path,
    home_dir: &Path,
    session_id: &str,
    sub_model: Option<&str>,
    cancel: CancellationToken,
) -> ProviderResult<Option<NativeCompactionResult>> {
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
    args.push("--resume".to_owned());
    args.push(session_id.to_owned());
    args.push("--".to_owned());
    args.push("/compact".to_owned());

    let mut cmd = Command::new(binary_path);
    cmd.args(&args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let Ok(mut child) = cmd.spawn() else {
        return Ok(None);
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        return Ok(None);
    };

    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let mut saw_compacting = false;
    let mut compact_failed = false;
    let mut result_text = String::new();
    let mut usage = TokenUsage::default();

    let deadline = tokio::time::Instant::now() + NATIVE_COMPACT_TIMEOUT;
    loop {
        line.clear();
        let read_res = tokio::select! {
            () = cancel.cancelled() => {
                let _ = child.kill().await;
                return Err(ProviderError::Cancelled);
            }
            () = tokio::time::sleep_until(deadline) => {
                let _ = child.kill().await;
                return Ok(None);
            }
            res = reader.read_line(&mut line) => res,
        };
        let Ok(n) = read_res else {
            break;
        };
        if n == 0 {
            break;
        }
        let Ok(row) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        match row.get("type").and_then(Value::as_str).unwrap_or_default() {
            "system" => {
                if row.get("status").and_then(Value::as_str) == Some("compacting")
                    || row.get("subtype").and_then(Value::as_str) == Some("compact_boundary")
                {
                    saw_compacting = true;
                }
                if row.get("compact_result").and_then(Value::as_str) == Some("failed") {
                    compact_failed = true;
                }
            }
            "result" => {
                if row.get("is_error").and_then(Value::as_bool) == Some(true) {
                    compact_failed = true;
                }
                if let Some(txt) = row
                    .get("result")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    txt.clone_into(&mut result_text);
                }
                if let Some(u) = row.get("usage").and_then(Value::as_object) {
                    usage = parse_usage_map(u);
                }
            }
            _ => {}
        }
    }

    let status = tokio::select! {
        () = cancel.cancelled() => {
            let _ = child.kill().await;
            return Err(ProviderError::Cancelled);
        }
        () = tokio::time::sleep_until(deadline) => {
            let _ = child.kill().await;
            return Ok(None);
        }
        st = child.wait() => st.ok(),
    };

    if !status.is_some_and(|s| s.success()) || compact_failed || !saw_compacting {
        return Ok(None);
    }

    let home = home_dir.to_path_buf();
    let sid = session_id.to_owned();
    let extracted = tokio::task::spawn_blocking(move || {
        let path = find_claude_session_file(&home, &sid)?;
        let raw = std::fs::read_to_string(path).ok()?;
        extract_claude_latest_compact_summary_from_str(&raw)
    })
    .await
    .ok()
    .flatten();

    let summary = extracted
        .or_else(|| (!result_text.is_empty()).then_some(result_text))
        .unwrap_or_else(|| format!("[Claude Code 原生上下文压缩已完成 · 会话 {session_id}]"));
    Ok(Some(NativeCompactionResult {
        summary,
        tokens: (usage.total() > 0).then_some(usage),
    }))
}

async fn run_codex_native_compact(
    binary_path: &Path,
    cwd: &Path,
    session_id: &str,
    sub_model: Option<&str>,
    cancel: CancellationToken,
) -> ProviderResult<Option<NativeCompactionResult>> {
    let mut args = vec!["app-server".to_owned()];
    if let Some(m) = sub_model {
        args.push("-c".to_owned());
        args.push(format!("model=\"{m}\""));
    }
    args.push("--listen".to_owned());
    args.push("stdio://".to_owned());

    let mut cmd = Command::new(binary_path);
    cmd.args(&args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let Ok(mut child) = cmd.spawn() else {
        return Ok(None);
    };
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill().await;
        return Ok(None);
    };

    let init_msg = format!(
        "{}\n",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "clientInfo": { "name": "pigu", "version": env!("CARGO_PKG_VERSION") } },
        })
    );
    if stdin.write_all(init_msg.as_bytes()).await.is_err() {
        let _ = child.kill().await;
        return Ok(None);
    }
    let _ = stdin.flush().await;

    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let mut compacted = false;
    let deadline = tokio::time::Instant::now() + CODEX_COMPACT_TIMEOUT;

    loop {
        line.clear();
        let read_res = tokio::select! {
            () = cancel.cancelled() => {
                let _ = child.kill().await;
                return Err(ProviderError::Cancelled);
            }
            () = tokio::time::sleep_until(deadline) => {
                let _ = child.kill().await;
                return Ok(None);
            }
            res = reader.read_line(&mut line) => res,
        };
        let Ok(n) = read_res else {
            break;
        };
        if n == 0 {
            break;
        }
        let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        let id = msg.get("id").and_then(Value::as_u64);
        if id == Some(1) {
            if msg.get("error").is_some() {
                break;
            }
            let next = format!(
                "{}\n{}\n",
                json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }),
                json!({ "jsonrpc": "2.0", "id": 2, "method": "thread/resume", "params": { "threadId": session_id } }),
            );
            if stdin.write_all(next.as_bytes()).await.is_err() {
                break;
            }
            let _ = stdin.flush().await;
            continue;
        }
        if id == Some(2) {
            if msg.get("error").is_some() {
                break;
            }
            let next = format!(
                "{}\n",
                json!({ "jsonrpc": "2.0", "id": 3, "method": "thread/compact/start", "params": { "threadId": session_id } }),
            );
            if stdin.write_all(next.as_bytes()).await.is_err() {
                break;
            }
            let _ = stdin.flush().await;
            continue;
        }
        if id == Some(3) && msg.get("error").is_some() {
            break;
        }
        let method = msg
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if method == "thread/compacted"
            || (method == "item/completed"
                && msg
                    .get("params")
                    .and_then(|p| p.get("item"))
                    .and_then(|i| i.get("type"))
                    .and_then(Value::as_str)
                    == Some("contextCompaction"))
        {
            compacted = true;
            break;
        }
    }

    let _ = child.kill().await;
    if !compacted {
        return Ok(None);
    }
    Ok(Some(NativeCompactionResult {
        summary: format!("[Codex 原生上下文压缩已完成 · 线程 {session_id}]"),
        tokens: None,
    }))
}

fn parse_usage_map(usage: &serde_json::Map<String, Value>) -> TokenUsage {
    let pick = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| usage.get(*k).and_then(Value::as_u64))
            .unwrap_or(0)
    };
    TokenUsage {
        input: pick(&["input_tokens", "inputTokens"]),
        output: pick(&["output_tokens", "outputTokens"]),
        reasoning: pick(&[
            "reasoning_tokens",
            "reasoningTokens",
            "thinking_tokens",
            "reasoning_output_tokens",
        ]),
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
                "cache_write_input_tokens",
                "cacheWriteTokens",
            ]),
        },
    }
}

async fn emit_usage_from_camel_or_snake(
    usage: &serde_json::Map<String, Value>,
    tx: &mpsc::Sender<ProviderResult<StreamChunk>>,
) {
    let parsed = parse_usage_map(usage);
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

    #[tokio::test]
    async fn parses_agy_stream_json_step_update_and_result_events() {
        let (tx, mut rx) = mpsc::channel(32);
        let mut state = CliStreamParseState::default();

        parse_cli_json_line(
            ExternalSourceApp::Agy,
            r#"{"event":"init","conversation_id":"conv-agy-1","init":{"cwd":"/tmp"}}"#,
            &mut state,
            &tx,
        )
        .await;
        parse_cli_json_line(
            ExternalSourceApp::Agy,
            r#"{"event":"step_update","step_update":{"conversation_id":"conv-agy-1","step_type":"tool","state":"ACTIVE","tool_name":"run_command"}}"#,
            &mut state,
            &tx,
        )
        .await;
        parse_cli_json_line(
            ExternalSourceApp::Agy,
            r#"{"event":"step_update","step_update":{"conversation_id":"conv-agy-1","step_type":"agent_response","thinking_delta":"checking","text_delta":"Hello "}}"#,
            &mut state,
            &tx,
        )
        .await;
        parse_cli_json_line(
            ExternalSourceApp::Agy,
            r#"{"event":"step_update","step_update":{"conversation_id":"conv-agy-1","step_type":"agent_response","text_delta":"world","usage":{"input_tokens":100,"output_tokens":20,"thinking_tokens":15,"cache_read_tokens":50}}}"#,
            &mut state,
            &tx,
        )
        .await;
        // Result event should NOT duplicate already-streamed text_delta.
        parse_cli_json_line(
            ExternalSourceApp::Agy,
            r#"{"event":"result","result":{"conversation_id":"conv-agy-1","status":"SUCCESS","response":"Hello world"}}"#,
            &mut state,
            &tx,
        )
        .await;
        drop(tx);

        let mut text = String::new();
        let mut reasoning = String::new();
        let mut sid = String::new();
        let mut tokens = TokenUsage::default();
        while let Some(Ok(chunk)) = rx.recv().await {
            match chunk {
                StreamChunk::TextDelta(t) => text.push_str(&t),
                StreamChunk::ReasoningDelta(r) => reasoning.push_str(&r),
                StreamChunk::NativeSessionId(s) => sid = s,
                StreamChunk::Usage(u) => tokens = u,
                _ => {}
            }
        }
        assert_eq!(sid, "conv-agy-1");
        assert_eq!(text, "Hello world");
        assert!(reasoning.contains("Antigravity 原生工具: run_command"));
        assert!(reasoning.contains("checking"));
        assert_eq!(tokens.input, 100);
        assert_eq!(tokens.output, 20);
        assert_eq!(tokens.reasoning, 15);
        assert_eq!(tokens.cache.read, 50);
    }

    #[tokio::test]
    async fn parses_agy_result_fallback_when_no_text_delta_emitted() {
        let (tx, mut rx) = mpsc::channel(16);
        let mut state = CliStreamParseState::default();
        parse_cli_json_line(
            ExternalSourceApp::Agy,
            r#"{"event":"result","result":{"conversation_id":"conv-2","status":"SUCCESS","response":"Final only"}}"#,
            &mut state,
            &tx,
        )
        .await;
        drop(tx);

        let mut text = String::new();
        while let Some(Ok(chunk)) = rx.recv().await {
            if let StreamChunk::TextDelta(t) = chunk {
                text.push_str(&t);
            }
        }
        assert_eq!(text, "Final only");
    }

    #[tokio::test]
    async fn parses_claude_stream_events_without_duplicating_assistant_or_result() {
        let (tx, mut rx) = mpsc::channel(32);
        let mut state = CliStreamParseState::default();

        parse_cli_json_line(
            ExternalSourceApp::Claude,
            r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"message_start","message":{"id":"msg_c1"}}}"#,
            &mut state,
            &tx,
        )
        .await;
        parse_cli_json_line(
            ExternalSourceApp::Claude,
            r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"plan"}}}"#,
            &mut state,
            &tx,
        )
        .await;
        parse_cli_json_line(
            ExternalSourceApp::Claude,
            r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Done"}}}"#,
            &mut state,
            &tx,
        )
        .await;
        parse_cli_json_line(
            ExternalSourceApp::Claude,
            r#"{"type":"assistant","message":{"id":"msg_c1","content":[{"type":"text","text":"Done"}]}}"#,
            &mut state,
            &tx,
        )
        .await;
        parse_cli_json_line(
            ExternalSourceApp::Claude,
            r#"{"type":"result","result":"Done"}"#,
            &mut state,
            &tx,
        )
        .await;
        drop(tx);

        let mut text = String::new();
        let mut reasoning = String::new();
        while let Some(Ok(chunk)) = rx.recv().await {
            match chunk {
                StreamChunk::TextDelta(t) => text.push_str(&t),
                StreamChunk::ReasoningDelta(r) => reasoning.push_str(&r),
                _ => {}
            }
        }
        assert_eq!(text, "Done");
        assert_eq!(reasoning, "plan");
    }

    #[test]
    fn extracts_agy_and_claude_native_compact_summaries() {
        let agy_log = concat!(
            "{\"type\":\"USER_INPUT\",\"content\":\"hi\"}\n",
            "{\"type\":\"CHECKPOINT\",\"content\":\"prefix <summary>Condensed handoff</summary> suffix\"}\n"
        );
        assert_eq!(
            extract_agy_latest_checkpoint_summary_from_str(agy_log).as_deref(),
            Some("Condensed handoff")
        );

        let claude_log = concat!(
            "{\"type\":\"system\",\"subtype\":\"compact_boundary\"}\n",
            "{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Claude summary\"}]}}\n"
        );
        assert_eq!(
            extract_claude_latest_compact_summary_from_str(claude_log).as_deref(),
            Some("Claude summary")
        );

        assert!(supports_native_slash_command(
            ExternalSourceApp::Agy,
            "compact",
            Path::new("/tmp"),
            None
        ));
        assert!(supports_native_slash_command(
            ExternalSourceApp::Codex,
            "compact",
            Path::new("/tmp"),
            None
        ));
        assert!(supports_native_slash_command(
            ExternalSourceApp::Claude,
            "plan",
            Path::new("/tmp"),
            None
        ));
        assert!(!supports_native_slash_command(
            ExternalSourceApp::Pi,
            "compact",
            Path::new("/tmp"),
            None
        ));
    }
}
