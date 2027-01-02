//! Native CLI agent engine discovery and streaming subprocess execution for all 9 engines:
//! `claude`, `codex`, `agy`, `deepseek-harness`, `cursor`, `pi`, `grok`, `workbuddy`, `opencode`.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
#[cfg(not(windows))]
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine;
use pigu_schema::session::{ExternalSourceApp, TokenCacheUsage, TokenUsage};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::error::{ProviderError, ProviderResult};
use crate::types::{
    ChatMessage, ChatRequest, LlmProvider, NativeCliContext, NativeMcpBridgeConfig, StreamChunk,
    UserContentPart,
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

fn executable_names(engine: ExternalSourceApp) -> &'static [&'static str] {
    match engine {
        ExternalSourceApp::Claude => &["claude"],
        ExternalSourceApp::Codex => &["codex"],
        ExternalSourceApp::Agy => &["agy", "antigravity"],
        ExternalSourceApp::DeepSeekHarness => &["dsh", "deepseek-harness"],
        ExternalSourceApp::Cursor => &["cursor-agent", "agent", "cursor"],
        ExternalSourceApp::Pi => &["pi"],
        ExternalSourceApp::Grok => &["grok", "grok-cli"],
        ExternalSourceApp::WorkBuddy => &["workbuddy", "codebuddy"],
        ExternalSourceApp::OpenCode => &["opencode"],
    }
}

/// Resolves the executable path for one specific native CLI engine across `PATH`, user bin dirs,
/// nvm, Homebrew, and platform desktop app bundles. On Windows, unwraps npm `codex.cmd` shims
/// to their vendored `codex.exe` binary when present.
#[must_use]
pub fn resolve_engine_binary(engine: ExternalSourceApp, home_dir: &Path) -> Option<PathBuf> {
    let names = executable_names(engine);
    let dirs = candidate_bin_dirs(home_dir);

    for name in names {
        for expanded in expand_platform_names(name) {
            for dir in &dirs {
                let candidate = dir.join(&expanded);
                if candidate.is_file() {
                    return Some(unwrap_windows_codex_shim(engine, candidate));
                }
            }
        }
    }

    app_bundle_candidates(engine, home_dir)
        .into_iter()
        .find(|candidate| candidate.is_file())
        .map(|cand| unwrap_windows_codex_shim(engine, cand))
}

fn unwrap_windows_codex_shim(engine: ExternalSourceApp, candidate: PathBuf) -> PathBuf {
    if engine != ExternalSourceApp::Codex {
        return candidate;
    }
    let is_shim = candidate
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
    if !is_shim {
        return candidate;
    }
    if let Some(parent) = candidate.parent() {
        let vendor_root = parent
            .join("node_modules")
            .join("@openai")
            .join("codex")
            .join("vendor");
        if let Ok(entries) = std::fs::read_dir(&vendor_root) {
            for entry in entries.flatten() {
                let exe = entry.path().join("codex").join("codex.exe");
                if exe.is_file() {
                    return exe;
                }
            }
        }
    }
    candidate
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

fn npmrc_bin_dir(home_dir: &Path) -> Option<PathBuf> {
    let raw = std::fs::read_to_string(home_dir.join(".npmrc")).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim() == "prefix"
        {
            let val = v.trim().trim_matches(['"', '\'']).trim();
            if val.is_empty() {
                continue;
            }
            let expanded = if let Some(rest) = val.strip_prefix("~/") {
                home_dir.join(rest)
            } else {
                PathBuf::from(val)
            };
            #[cfg(windows)]
            {
                return Some(expanded);
            }
            #[cfg(not(windows))]
            {
                return Some(expanded.join("bin"));
            }
        }
    }
    None
}

#[cfg(not(windows))]
fn login_shell_path_dirs() -> &'static [PathBuf] {
    static CACHED: OnceLock<Vec<PathBuf>> = OnceLock::new();
    CACHED.get_or_init(|| {
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty() && Path::new(s.trim()).is_file())
            .unwrap_or_else(|| {
                if cfg!(target_os = "macos") {
                    "/bin/zsh".to_owned()
                } else {
                    "/bin/bash".to_owned()
                }
            });
        // Use `-ilc` so both `.zprofile`/`.bash_profile` and `.zshrc`/`.bashrc` PATH exports load
        // when Pigu Desktop is launched from macOS Finder/Dock with bare `/usr/bin:/bin`.
        let Ok(mut child) = std::process::Command::new(&shell)
            .args(["-ilc", r#"printf '__PIGU_PATH__%s__PIGU_END__' "$PATH""#])
            .env("TERM", "dumb")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return Vec::new();
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(15));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Vec::new();
                }
            }
        }
        let Ok(out) = child.wait_with_output() else {
            return Vec::new();
        };
        let text = String::from_utf8_lossy(&out.stdout);
        let Some(start) = text.find("__PIGU_PATH__") else {
            return Vec::new();
        };
        let rest = &text[start + "__PIGU_PATH__".len()..];
        let Some(end) = rest.find("__PIGU_END__") else {
            return Vec::new();
        };
        std::env::split_paths(&rest[..end])
            .filter(|p| p.is_dir())
            .collect()
    })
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
        home_dir.join(".asdf").join("shims"),
        home_dir
            .join(".fnm")
            .join("aliases")
            .join("default")
            .join("bin"),
        home_dir.join(".local").join("share").join("pnpm"),
        home_dir
            .join(".local")
            .join("share")
            .join("mise")
            .join("shims"),
        home_dir.join(".opencode").join("bin"),
        home_dir.join(".mounty").join("AL").join("node").join("bin"),
    ];

    if let Some(npm_bin) = npmrc_bin_dir(home_dir) {
        dirs.push(npm_bin);
    }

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
        dirs.extend(login_shell_path_dirs().iter().cloned());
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
            dirs.push(
                local_path
                    .join("Programs")
                    .join("Cursor")
                    .join("resources")
                    .join("app")
                    .join("bin"),
            );
            dirs.push(local_path.join("Programs").join("Claude"));
            dirs.push(
                local_path
                    .join("Programs")
                    .join("DeepSeek Harness")
                    .join("resources")
                    .join("runtime")
                    .join("cli")
                    .join("bin"),
            );
            dirs.push(
                local_path
                    .join("Programs")
                    .join("WorkBuddy")
                    .join("resources")
                    .join("runtime")
                    .join("cli")
                    .join("bin"),
            );
            dirs.push(local_path.join("Programs").join("OpenCode").join("bin"));
        }
        if let Ok(pf) = std::env::var("ProgramFiles") {
            let pf_path = PathBuf::from(pf);
            dirs.push(pf_path.join("Antigravity").join("bin"));
            dirs.push(
                pf_path
                    .join("Cursor")
                    .join("resources")
                    .join("app")
                    .join("bin"),
            );
        }
        dirs.push(home_dir.join("scoop").join("shims"));
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path_var));
    }
    dirs
}

fn app_bundle_candidates(engine: ExternalSourceApp, home_dir: &Path) -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let mut out = Vec::new();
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
        out
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (engine, home_dir);
        Vec::new()
    }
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
    /// When `true`, stdout thread/session IDs must NOT overwrite the session's active `nativeSessionID`
    /// (used for ephemeral native subcommands such as `codex exec review --ephemeral`).
    pub preserve_session_id: bool,
}

fn parse_codex_review_slash(prompt: &str) -> Option<&str> {
    let trimmed = prompt.trim();
    let rest = trimmed.strip_prefix("/review")?;
    if rest.is_empty() {
        return Some("");
    }
    if rest.starts_with(char::is_whitespace) {
        return Some(rest.trim());
    }
    None
}

fn looks_like_git_commit_sha(token: &str) -> bool {
    (7..=40).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Optional per-invocation overrides passed to [`build_cli_invocation`].
#[derive(Debug, Clone, Default)]
pub struct NativeCliInvocationOptions<'a> {
    /// Loopback Pigu Built-in MCP Bridge URL.
    pub mcp_url: Option<&'a str>,
    /// Temporary Claude MCP JSON config file path.
    pub claude_mcp_config: Option<&'a Path>,
    /// Optional extra system prompt passed via Claude `--append-system-prompt`.
    pub claude_append_system: Option<&'a str>,
    /// Materialized temporary image files attached to the current turn.
    pub image_paths: &'a [PathBuf],
    /// When `true`, configure read-only planning flags instead of auto-bypassing writes.
    pub plan_mode: bool,
    /// Optional workspace directory for Claude `--add-dir` / Codex `/review` git ref detection.
    pub cwd: Option<&'a Path>,
    /// Optional extra directory readable by Claude `--add-dir` (e.g. session-context JSONL dir).
    pub context_dir: Option<&'a Path>,
    /// Optional temporary YAML patch file for `DeepSeekHarness` `--patch <path>`.
    pub dsh_patch_file: Option<&'a Path>,
    /// When `true`, prepend `agent` subcommand for `Cursor` (when resolved binary is `cursor`).
    pub cursor_use_agent_subcommand: bool,
}

fn is_git_ref_in_dir(cwd: &Path, candidate: &str) -> bool {
    if candidate.is_empty() || candidate.contains(char::is_whitespace) {
        return false;
    }
    let mut cmd = std::process::Command::new("git");
    cmd.args(["rev-parse", "--verify", "--quiet", candidate])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.status().is_ok_and(|s| s.success())
}

/// Builds the exact command-line invocation for each of the 9 native CLI engines.
#[must_use]
pub fn build_cli_invocation(
    engine: ExternalSourceApp,
    prompt: &str,
    sub_model: Option<&str>,
    variant: Option<&str>,
    native_session_id: Option<&str>,
    opts: &NativeCliInvocationOptions<'_>,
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
            ]);
            if opts.plan_mode {
                args.push("--permission-mode".to_owned());
                args.push("plan".to_owned());
            } else {
                args.push("--dangerously-skip-permissions".to_owned());
            }
            if let Some(m) = sub_model {
                args.push("--model".to_owned());
                args.push(m.to_owned());
            }
            if let Some(e) = effort {
                args.push("--effort".to_owned());
                args.push(e.to_owned());
            }
            if let Some(append) = opts
                .claude_append_system
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                args.push("--append-system-prompt".to_owned());
                args.push(append.to_owned());
            }
            if let Some(dir) = opts.cwd.filter(|p| !p.as_os_str().is_empty()) {
                args.push("--add-dir".to_owned());
                args.push(dir.display().to_string());
            }
            if let Some(ctx_dir) = opts.context_dir.filter(|p| !p.as_os_str().is_empty()) {
                args.push("--add-dir".to_owned());
                args.push(ctx_dir.display().to_string());
            }
            if let Some(cfg) = opts.claude_mcp_config {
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
                    preserve_session_id: false,
                }
            } else {
                args.push("--".to_owned());
                args.push(prompt.to_owned());
                NativeCliInvocation {
                    args,
                    stdin_payload: None,
                    json_lines: true,
                    preserve_session_id: false,
                }
            }
        }
        ExternalSourceApp::Codex => {
            if let Some(review_args) = parse_codex_review_slash(prompt) {
                let mut args = vec![
                    "exec".to_owned(),
                    "review".to_owned(),
                    "--json".to_owned(),
                    "--dangerously-bypass-approvals-and-sandbox".to_owned(),
                    "--skip-git-repo-check".to_owned(),
                ];
                let preserve_session_id = native_session_id.is_some();
                if preserve_session_id {
                    args.push("--ephemeral".to_owned());
                }
                if let Some(m) = sub_model {
                    args.push("-c".to_owned());
                    args.push(format!("model=\"{m}\""));
                }
                if let Some(e) = effort {
                    let codex_effort = if e == "max" { "xhigh" } else { e };
                    args.push("-c".to_owned());
                    args.push(format!("model_reasoning_effort=\"{codex_effort}\""));
                }
                let stdin_payload = if review_args.is_empty() {
                    args.push("--uncommitted".to_owned());
                    None
                } else if review_args.starts_with("--uncommitted")
                    || review_args.starts_with("--base")
                    || review_args.starts_with("--commit")
                {
                    for token in review_args.split_whitespace() {
                        args.push(token.to_owned());
                    }
                    None
                } else if looks_like_git_commit_sha(review_args) {
                    args.push("--commit".to_owned());
                    args.push(review_args.to_owned());
                    None
                } else if opts
                    .cwd
                    .is_some_and(|dir| is_git_ref_in_dir(dir, review_args))
                {
                    args.push("--base".to_owned());
                    args.push(review_args.to_owned());
                    None
                } else {
                    args.push("-".to_owned());
                    Some(review_args.to_owned())
                };
                return NativeCliInvocation {
                    args,
                    stdin_payload,
                    json_lines: true,
                    preserve_session_id,
                };
            }
            let mut args = vec!["exec".to_owned()];
            if let Some(sid) = native_session_id {
                args.push("resume".to_owned());
                args.push(sid.to_owned());
            }
            args.push("-".to_owned());
            args.push("--json".to_owned());
            if opts.plan_mode {
                if native_session_id.is_none() {
                    args.push("--sandbox".to_owned());
                    args.push("read-only".to_owned());
                } else {
                    args.push("-c".to_owned());
                    args.push("sandbox_mode=\"read-only\"".to_owned());
                }
                args.push("-c".to_owned());
                args.push("approval_policy=\"never\"".to_owned());
            } else {
                args.push("--dangerously-bypass-approvals-and-sandbox".to_owned());
            }
            args.push("--skip-git-repo-check".to_owned());
            for img in opts.image_paths {
                args.push(format!("--image={}", img.display()));
            }
            if let Some(m) = sub_model {
                args.push("-c".to_owned());
                args.push(format!("model=\"{m}\""));
            }
            if let Some(e) = effort {
                let codex_effort = if e == "max" { "xhigh" } else { e };
                args.push("-c".to_owned());
                args.push(format!("model_reasoning_effort=\"{codex_effort}\""));
            }
            if let Some(url) = opts.mcp_url {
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
                preserve_session_id: false,
            }
        }
        ExternalSourceApp::Agy => {
            let use_stdin = prompt.len() > CLI_INLINE_PROMPT_MAX_BYTES;
            let mut args = Vec::new();
            if use_stdin {
                args.push("--input-format".to_owned());
                args.push("stream-json".to_owned());
            }
            args.extend(["--output-format".to_owned(), "stream-json".to_owned()]);
            if opts.plan_mode {
                args.push("--mode".to_owned());
                args.push("plan".to_owned());
            } else {
                args.push("--dangerously-skip-permissions".to_owned());
            }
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
                    preserve_session_id: false,
                }
            } else {
                args.push("-p".to_owned());
                args.push(prompt.to_owned());
                NativeCliInvocation {
                    args,
                    stdin_payload: None,
                    json_lines: true,
                    preserve_session_id: false,
                }
            }
        }
        ExternalSourceApp::DeepSeekHarness => {
            let mut args = vec![
                "--profile".to_owned(),
                "headless".to_owned(),
                "--json".to_owned(),
            ];
            if let Some(patch) = opts.dsh_patch_file {
                args.push("--patch".to_owned());
                args.push(patch.display().to_string());
            }
            if let Some(sid) = native_session_id {
                args.push("--session-id".to_owned());
                args.push(sid.to_owned());
            }
            args.push(prompt.to_owned());
            NativeCliInvocation {
                args,
                stdin_payload: None,
                json_lines: true,
                preserve_session_id: false,
            }
        }
        ExternalSourceApp::Cursor => {
            let mut args = Vec::new();
            if opts.cursor_use_agent_subcommand {
                args.push("agent".to_owned());
            }
            args.extend([
                "-p".to_owned(),
                "--output-format".to_owned(),
                "stream-json".to_owned(),
            ]);
            if !opts.plan_mode {
                args.push("--force".to_owned());
            }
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
                preserve_session_id: false,
            }
        }
        ExternalSourceApp::OpenCode => {
            let mut args = vec!["run".to_owned(), "--format".to_owned(), "json".to_owned()];
            if !opts.plan_mode {
                args.push("--auto".to_owned());
            }
            if let Some(m) = sub_model {
                args.push("-m".to_owned());
                if let Some(e) = effort {
                    args.push(format!("{m}#{e}"));
                } else {
                    args.push(m.to_owned());
                }
            }
            for img in opts.image_paths {
                args.push("-f".to_owned());
                args.push(img.display().to_string());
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
                preserve_session_id: false,
            }
        }
        ExternalSourceApp::Pi => {
            let mut args = vec!["-p".to_owned()];
            if let Some(m) = sub_model {
                args.push("--model".to_owned());
                args.push(m.to_owned());
            }
            if let Some(e) = effort {
                args.push("--thinking".to_owned());
                args.push(e.to_owned());
            }
            if let Some(sid) = native_session_id {
                args.push("--session".to_owned());
                args.push(sid.to_owned());
            }
            args.push(prompt.to_owned());
            NativeCliInvocation {
                args,
                stdin_payload: None,
                json_lines: false,
                preserve_session_id: false,
            }
        }
        ExternalSourceApp::Grok => {
            let mut args = vec!["-p".to_owned()];
            if let Some(m) = sub_model {
                args.push("-m".to_owned());
                args.push(m.to_owned());
            }
            args.push(prompt.to_owned());
            NativeCliInvocation {
                args,
                stdin_payload: None,
                json_lines: false,
                preserve_session_id: false,
            }
        }
        ExternalSourceApp::WorkBuddy => {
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
                preserve_session_id: false,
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
                    UserContentPart::ImageBase64 { .. } | UserContentPart::FileBase64 { .. } => {
                        None
                    }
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

fn write_fallback_context_jsonl(
    home_dir: Option<&Path>,
    session_id: &str,
    prior_turns: &[(String, String)],
) -> Option<PathBuf> {
    if prior_turns.is_empty() {
        return None;
    }
    let dir = home_dir.map_or_else(
        || std::env::temp_dir().join("pigu-session-context"),
        |home| home.join(".cache").join("pigu").join("session-context"),
    );
    std::fs::create_dir_all(&dir).ok()?;
    let safe_id: String = session_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let filename = if safe_id.is_empty() {
        "temp.jsonl".to_owned()
    } else {
        format!("{safe_id}.jsonl")
    };
    let file_path = dir.join(filename);
    let mut content = String::new();
    for (idx, (role, text)) in prior_turns.iter().enumerate() {
        if let Ok(line) = serde_json::to_string(&json!({
            "seq": idx + 1,
            "role": role,
            "content": text,
        })) {
            content.push_str(&line);
            content.push('\n');
        }
    }
    std::fs::write(&file_path, content).ok()?;
    Some(file_path)
}

fn slice_utf8_tail_chars(text: &str, max_chars: usize) -> &str {
    let total = text.chars().count();
    if total <= max_chars {
        return text;
    }
    let skip = total - max_chars;
    match text.char_indices().nth(skip) {
        Some((byte_idx, _)) => &text[byte_idx..],
        None => text,
    }
}

/// Builds the prompt fed to a native CLI subprocess along with an optional JSONL handoff file path.
///
/// When resuming an upstream native session (`native_session_id.is_some()`), only the latest user
/// message is forwarded because the upstream engine owns its thread history. When no upstream
/// session exists yet (`native_session_id.is_none()`, e.g. cross-model/cross-engine switch,
/// return from a Cloud API turn, or post-compaction handoff) and prior turns exist in
/// `request.messages`, writes the full prior transcript to `~/.cache/pigu/session-context/<id>.jsonl`
/// and wraps a recent inline excerpt + file pointer in `<conversation_context>` so the new model
/// seamlessly continues the conversation (and can directly read the full JSONL file if needed).
fn build_cli_prompt_with_handoff(
    request: &ChatRequest,
    home_dir: Option<&Path>,
) -> (String, Option<PathBuf>) {
    let latest = latest_user_prompt(request);
    if request.native_session_id.is_some()
        || request.messages.len() <= 1
        || latest.trim_start().starts_with('/')
    {
        return (latest, None);
    }

    let last_user_idx = request
        .messages
        .iter()
        .rposition(|msg| matches!(msg, ChatMessage::User(_)));
    let prior_end = last_user_idx.unwrap_or(request.messages.len());
    let prior = &request.messages[..prior_end];
    if prior.is_empty() {
        return (latest, None);
    }

    let mut prior_turns: Vec<(String, String)> = Vec::new();
    for msg in prior {
        let (role, body) = match msg {
            ChatMessage::User(parts) => {
                let text = parts
                    .iter()
                    .filter_map(|p| match p {
                        UserContentPart::Text(t) => Some(t.as_str()),
                        UserContentPart::ImageBase64 { .. }
                        | UserContentPart::FileBase64 { .. } => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                ("user", text)
            }
            ChatMessage::Assistant(blocks) => {
                let text = blocks
                    .iter()
                    .filter_map(|b| match b {
                        crate::types::AssistantMessageBlock::Text(t) => Some(t.as_str()),
                        crate::types::AssistantMessageBlock::Reasoning(_)
                        | crate::types::AssistantMessageBlock::ReasoningNative { .. }
                        | crate::types::AssistantMessageBlock::ToolCall { .. } => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                ("assistant", text)
            }
            ChatMessage::ToolResult { .. } => continue,
        };
        let trimmed = body.trim();
        if trimmed.is_empty() {
            continue;
        }
        prior_turns.push((role.to_owned(), trimmed.to_owned()));
    }

    if prior_turns.is_empty() {
        return (latest, None);
    }

    let context_file = write_fallback_context_jsonl(home_dir, &request.session_id, &prior_turns);
    let recent_start = prior_turns.len().saturating_sub(12);
    let mut inline = String::new();
    for (role, text) in &prior_turns[recent_start..] {
        if !inline.is_empty() {
            inline.push_str("\n\n");
        }
        let label = if role == "user" { "用户" } else { "助手" };
        inline.push('[');
        inline.push_str(label);
        inline.push_str("]: ");
        inline.push_str(text);
    }
    let inline_trimmed = slice_utf8_tail_chars(&inline, 8_000);

    let header = context_file.as_ref().map_or_else(
        || "以下是此前由其他模型或会话产生的对话上下文：".to_owned(),
        |path| {
            format!(
                "以下是此前由其他模型或会话产生的对话上下文（完整历史 JSONL 位于 {}，如需回溯更早细节可直接读取该文件）：",
                path.display()
            )
        },
    );

    let prompt = format!(
        "<conversation_context>\n{header}\n{inline_trimmed}\n</conversation_context>\n\n{latest}"
    );
    (prompt, context_file)
}

#[cfg(test)]
fn build_cli_prompt_from_request(request: &ChatRequest) -> String {
    build_cli_prompt_with_handoff(request, None).0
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

fn prepare_dsh_patch_file(sub_model: &str) -> Option<TempFileGuard> {
    let trimmed = sub_model.trim();
    if trimmed.is_empty() {
        return None;
    }
    let file_name = format!(
        "pigu-dsh-patch-{}-{}.yaml",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    let path = std::env::temp_dir().join(file_name);
    let quoted = serde_json::to_string(trimmed).ok()?;
    std::fs::write(&path, format!("model: {quoted}\n")).ok()?;
    Some(TempFileGuard(path))
}

fn prepare_large_prompt_file(prompt: &str) -> Option<TempFileGuard> {
    let file_name = format!(
        "pigu-prompt-{}-{}.md",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    let path = std::env::temp_dir().join(file_name);
    std::fs::write(&path, prompt).ok()?;
    Some(TempFileGuard(path))
}

fn build_platform_cli_command(binary_path: &Path, args: &[String]) -> Command {
    #[cfg(windows)]
    {
        let is_batch = binary_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
        if is_batch {
            let mut cmd = Command::new("cmd.exe");
            cmd.arg("/C").arg(binary_path).args(args);
            return cmd;
        }
    }
    let mut cmd = Command::new(binary_path);
    cmd.args(args);
    cmd
}

fn build_enriched_cli_path(home_dir: &Path) -> Option<std::ffi::OsString> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    for dir in candidate_bin_dirs(home_dir) {
        if dir.is_dir() && seen.insert(dir.clone()) {
            dirs.push(dir);
        }
    }
    if dirs.is_empty() {
        return None;
    }
    std::env::join_paths(dirs).ok()
}

/// Applies desktop-safe `PATH`, loopback `NO_PROXY`, and OS system HTTP proxy env vars to a
/// spawned native CLI command so `#!/usr/bin/env node` shims and upstream API/OAuth traffic
/// work identically whether launched from a shell or a GUI app bundle.
pub(crate) fn apply_cli_runtime_env(cmd: &mut Command, home_dir: Option<&Path>) {
    let resolved_home = home_dir
        .map(Path::to_path_buf)
        .or_else(resolve_user_home_dir);
    if let Some(ref home) = resolved_home
        && let Some(enriched_path) = build_enriched_cli_path(home)
    {
        cmd.env("PATH", enriched_path);
    }
    let merged_no_proxy = merge_loopback_no_proxy();
    cmd.env("NO_PROXY", &merged_no_proxy)
        .env("no_proxy", &merged_no_proxy);
    if !crate::proxy::has_explicit_proxy_env()
        && let Some(proxy_url) = crate::proxy::detect_system_http_proxy()
    {
        cmd.env("HTTP_PROXY", &proxy_url)
            .env("HTTPS_PROXY", &proxy_url)
            .env("http_proxy", &proxy_url)
            .env("https_proxy", &proxy_url);
    }
}

fn merge_loopback_no_proxy() -> String {
    let existing = std::env::var("NO_PROXY")
        .or_else(|_| std::env::var("no_proxy"))
        .unwrap_or_default();
    let mut parts: Vec<String> = existing
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    for host in ["127.0.0.1", "localhost", "::1"] {
        if !parts.iter().any(|p| p.eq_ignore_ascii_case(host)) {
            parts.push(host.to_owned());
        }
    }
    parts.join(",")
}

async fn terminate_cli_child(child: &mut tokio::process::Child) {
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        let mut killer = Command::new("taskkill");
        killer
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        let _ = killer.status().await;
    }
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        // Signal the entire process group (created via `process_group(0)`) so grandchild
        // processes spawned by the CLI do not survive cancellation.
        let mut killer = Command::new("kill");
        killer
            .args(["-KILL", &format!("-{pid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _ = killer.status().await;
    }
    let _ = child.kill().await;
}

fn resolve_user_home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(profile));
        }
        if let (Some(drive), Some(path)) = (
            std::env::var_os("HOMEDRIVE").filter(|v| !v.is_empty()),
            std::env::var_os("HOMEPATH").filter(|v| !v.is_empty()),
        ) {
            let mut combined = drive;
            combined.push(path);
            return Some(PathBuf::from(combined));
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_dir() || !p.to_string_lossy().starts_with('/'))
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
            .map(PathBuf::from)
    }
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
    let home = resolve_user_home_dir()?;
    let candidates: Vec<PathBuf> = if cfg!(windows) {
        vec![
            home.join(".pigu").join("bin").join("pigu.exe"),
            home.join(".opencode").join("bin").join("pigu.exe"),
        ]
    } else {
        vec![
            home.join(".pigu/bin/pigu"),
            home.join(".opencode/bin/pigu"),
            PathBuf::from("/Applications/Pigu.app/Contents/Resources/pigu"),
        ]
    };
    candidates.into_iter().find(|cand| cand.is_file())
}

fn ensure_agy_pigu_mcp_config() {
    let Some(pigu_bin) = resolve_pigu_cli_for_mcp_bridge() else {
        return;
    };
    let Some(home) = resolve_user_home_dir() else {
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

fn image_extension_for_mime(mime: &str) -> &'static str {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/bmp" => "bmp",
        "image/svg+xml" => "svg",
        _ => "png",
    }
}

/// Decodes base64 image attachments from the latest user message into temporary files owned
/// by RAII guards so they are automatically removed once the native CLI subprocess finishes.
fn materialize_latest_user_images(request: &ChatRequest) -> Vec<(TempFileGuard, String)> {
    let Some(parts) = request.messages.iter().rev().find_map(|msg| match msg {
        ChatMessage::User(parts) => Some(parts),
        _ => None,
    }) else {
        return Vec::new();
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let pid = std::process::id();
    let mut out = Vec::new();
    for (idx, part) in parts.iter().enumerate() {
        if let UserContentPart::ImageBase64 { mime, data } = part {
            let cleaned: String = data.chars().filter(|c| !c.is_whitespace()).collect();
            let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(&cleaned) else {
                continue;
            };
            let ext = image_extension_for_mime(mime);
            let path = std::env::temp_dir().join(format!("pigu-img-{pid}-{nanos}-{idx}.{ext}"));
            if std::fs::write(&path, &bytes).is_ok() {
                out.push((TempFileGuard(path), mime.clone()));
            }
        }
    }
    out
}

fn build_claude_append_system(context: Option<&NativeCliContext>) -> Option<String> {
    let ctx = context?;
    let mut blocks = Vec::new();
    if let Some(mem) = ctx
        .memories
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        blocks.push(mem.to_owned());
    }
    if let Some(ide) = ctx
        .ide_context
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        blocks.push(ide.to_owned());
    }
    (!blocks.is_empty()).then(|| blocks.join("\n\n"))
}

fn format_cli_prompt(
    engine: ExternalSourceApp,
    base_prompt: &str,
    native_session_id: Option<&str>,
    bridge: Option<&NativeMcpBridgeConfig>,
    context: Option<&NativeCliContext>,
    attached_images: &[(PathBuf, String)],
) -> String {
    let trimmed_base = base_prompt.trim();
    // Native slash commands (`/plan`, `/goal`, `/review`, `/boost`, `/<skill>`, etc.) must remain
    // at index 0 so upstream CLIs recognize and expand them natively.
    if trimmed_base.starts_with('/') {
        return base_prompt.to_owned();
    }

    let mut sections: Vec<String> = Vec::new();
    let plan_mode = context.is_some_and(|c| c.plan_mode);

    if plan_mode && !matches!(engine, ExternalSourceApp::Claude | ExternalSourceApp::Agy) {
        sections.push(
            "<execution_mode>\nPLAN MODE (read-only): Inspect the codebase and produce a concise, concrete step-by-step plan for user approval. Do NOT modify files or run mutating commands.\n</execution_mode>".to_owned(),
        );
    }

    // Claude receives persistent memories and VS Code context cleanly via `--append-system-prompt`.
    // Other native CLIs receive structured context tags directly ahead of the user prompt.
    if engine != ExternalSourceApp::Claude
        && let Some(ctx) = context
    {
        if native_session_id.is_none()
            && let Some(mem) = ctx
                .memories
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            sections.push(format!("<pigu_memories>\n{mem}\n</pigu_memories>"));
        }
        if let Some(ide) = ctx
            .ide_context
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            sections.push(format!("<ide_context>\n{ide}\n</ide_context>"));
        }
    }

    if let Some(bridge) = bridge
        && let Some(instructions) = bridge
            .instructions
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let is_multi_agent = matches!(
            bridge.collaboration_mode.as_deref(),
            Some("subagent" | "swarm")
        );
        if native_session_id.is_none() || is_multi_agent {
            sections.push(format!(
                "<collaboration_mode>\n{instructions}\n</collaboration_mode>"
            ));
        }
    }

    let body = if trimmed_base.is_empty() && !attached_images.is_empty() {
        "Please inspect the attached image(s).".to_owned()
    } else {
        base_prompt.to_owned()
    };
    if !body.is_empty() {
        sections.push(body);
    }

    // Codex natively attaches images via `--image=<path>`; other CLIs inspect them via local path.
    if engine != ExternalSourceApp::Codex && !attached_images.is_empty() {
        let lines: Vec<String> = attached_images
            .iter()
            .map(|(path, mime)| {
                format!(
                    "- {} ({mime}) — inspect this image directly with your file-reading/vision tool",
                    path.display()
                )
            })
            .collect();
        sections.push(format!(
            "<attached_images>\n{}\n</attached_images>",
            lines.join("\n")
        ));
    }

    sections.join("\n\n")
}

#[async_trait]
impl LlmProvider for NativeCliProvider {
    async fn stream(
        &self,
        request: ChatRequest,
        tx: mpsc::Sender<ProviderResult<StreamChunk>>,
        cancel: CancellationToken,
    ) -> ProviderResult<()> {
        let image_guards = materialize_latest_user_images(&request);
        let image_meta: Vec<(PathBuf, String)> = image_guards
            .iter()
            .map(|(guard, mime)| (guard.0.clone(), mime.clone()))
            .collect();
        let image_paths: Vec<PathBuf> = image_guards.iter().map(|(g, _)| g.0.clone()).collect();

        let home_dir = resolve_user_home_dir();
        let (raw_prompt, handoff_file) =
            build_cli_prompt_with_handoff(&request, home_dir.as_deref());
        let handoff_dir = handoff_file
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let prompt = format_cli_prompt(
            self.engine,
            &raw_prompt,
            request.native_session_id.as_deref(),
            request.mcp_bridge.as_ref(),
            request.native_context.as_ref(),
            &image_meta,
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
        let dsh_patch_guard = if self.engine == ExternalSourceApp::DeepSeekHarness {
            sub_model.and_then(prepare_dsh_patch_file)
        } else {
            None
        };
        let claude_append_system = if self.engine == ExternalSourceApp::Claude {
            build_claude_append_system(request.native_context.as_ref())
        } else {
            None
        };
        if self.engine == ExternalSourceApp::Agy && mcp_url.is_some() {
            ensure_agy_pigu_mcp_config();
        }

        // Prevent hitting Windows 32KB CreateProcess argv limit for non-stdin CLIs.
        let mut _large_prompt_guard: Option<TempFileGuard> = None;
        let effective_prompt = if cfg!(windows)
            && prompt.len() > 24_000
            && !matches!(
                self.engine,
                ExternalSourceApp::Claude | ExternalSourceApp::Codex | ExternalSourceApp::Agy
            )
            && let Some(guard) = prepare_large_prompt_file(&prompt)
        {
            let p = guard.0.display().to_string();
            _large_prompt_guard = Some(guard);
            format!(
                "Read the complete user prompt and instructions from `{p}` and respond directly."
            )
        } else {
            prompt
        };

        let cursor_use_agent_subcommand = self.engine == ExternalSourceApp::Cursor
            && self
                .binary_path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case("cursor"));

        let invocation_opts = NativeCliInvocationOptions {
            mcp_url,
            claude_mcp_config: claude_mcp_guard.as_ref().map(|g| g.0.as_path()),
            claude_append_system: claude_append_system.as_deref(),
            image_paths: &image_paths,
            plan_mode: request.native_context.as_ref().is_some_and(|c| c.plan_mode),
            cwd: Some(request.cwd.as_path()),
            context_dir: handoff_dir.as_deref(),
            dsh_patch_file: dsh_patch_guard.as_ref().map(|g| g.0.as_path()),
            cursor_use_agent_subcommand,
        };
        let invocation = build_cli_invocation(
            self.engine,
            &effective_prompt,
            sub_model,
            request.model.variant.as_deref(),
            request.native_session_id.as_deref(),
            &invocation_opts,
        );

        let mut cmd = build_platform_cli_command(&self.binary_path, &invocation.args);
        cmd.current_dir(&request.cwd)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // Enrich PATH for GUI-launched apps, preserve loopback NO_PROXY, and pass OS system proxy.
        apply_cli_runtime_env(&mut cmd, None);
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
            if let Ok(key) =
                std::env::var("PIGU_DSH_API_KEY").or_else(|_| std::env::var("DEEPSEEK_API_KEY"))
                && !key.trim().is_empty()
            {
                cmd.env("PIGU_DSH_API_KEY", key.trim());
            }
        }
        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        #[cfg(unix)]
        {
            cmd.process_group(0);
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
                    // Keep draining stderr until EOF so closing the read pipe early never
                    // triggers SIGPIPE/EPIPE in verbose CLI runs; cap retained buffer to 16 KB.
                    if buf.len() < 16_384 {
                        buf.push_str(&line);
                    }
                    line.clear();
                }
            }
            buf
        });

        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let mut parse_state = CliStreamParseState {
            preserve_session_id: invocation.preserve_session_id,
            cwd: request.cwd.clone(),
            ..CliStreamParseState::default()
        };

        loop {
            line.clear();
            let read_res = tokio::select! {
                () = cancel.cancelled() => {
                    terminate_cli_child(&mut child).await;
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
                terminate_cli_child(&mut child).await;
                return Err(ProviderError::Cancelled);
            }
            st = child.wait() => st?,
        };
        let stderr_text = stderr_handle.await.unwrap_or_default();

        if !status.success() || parse_state.had_error {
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
    preserve_session_id: bool,
    cwd: PathBuf,
    active_tools: BTreeMap<String, (String, Value)>,
    todo_seq: u32,
}

const MAX_NATIVE_TOOL_OUTPUT_BYTES: usize = 32_768;
const MAX_SYNTHETIC_DIFF_FILE_BYTES: u64 = 65_536;

fn truncate_utf8(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n…(truncated)", &raw[..end])
}

fn unwrap_shell_command(raw: &str) -> String {
    let trimmed = raw.trim();
    for prefix in [
        "/bin/zsh -lc ",
        "/bin/bash -lc ",
        "/bin/sh -lc ",
        "/bin/sh -c ",
        "zsh -lc ",
        "bash -lc ",
        "sh -c ",
    ] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let body = rest.trim();
            if body.len() >= 2 && body.starts_with('\'') && body.ends_with('\'') {
                let inner = &body[1..body.len() - 1];
                if !inner.contains('\'') || inner.contains("'\\''") {
                    return inner.replace("'\\''", "'");
                }
            }
            if body.len() >= 2 && body.starts_with('"') && body.ends_with('"') {
                let inner = &body[1..body.len() - 1];
                if !inner.contains('"') {
                    return inner.to_owned();
                }
            }
        }
    }
    trimmed.to_owned()
}

fn first_str_field<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn normalize_todo_status(raw: &str, active_hint: bool) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "completed" | "done" => "completed",
        "in_progress" | "in-progress" | "active" | "running" => "in_progress",
        "cancelled" | "canceled" | "skipped" => "cancelled",
        _ if active_hint => "in_progress",
        _ => "pending",
    }
}

fn normalize_todos_value(raw: &Value, mark_first_in_progress: bool) -> Vec<Value> {
    let items = raw
        .get("todos")
        .or_else(|| raw.get("steps"))
        .or_else(|| raw.get("items"))
        .or_else(|| raw.get("plan"))
        .and_then(Value::as_array)
        .or_else(|| raw.as_array());
    let Some(arr) = items else {
        return Vec::new();
    };
    let mut marked_active = false;
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(content) = first_str_field(entry, &["content", "text", "title", "step"]) else {
            continue;
        };
        let status = if let Some(done) = entry.get("completed").and_then(Value::as_bool) {
            if done {
                "completed"
            } else if mark_first_in_progress && !marked_active {
                marked_active = true;
                "in_progress"
            } else {
                "pending"
            }
        } else if let Some(st) = entry.get("status").and_then(Value::as_str) {
            let norm = normalize_todo_status(st, false);
            if norm == "in_progress" {
                marked_active = true;
            }
            norm
        } else {
            "pending"
        };
        out.push(json!({ "content": content, "status": status }));
    }
    out
}

fn normalize_native_tool(raw_name: &str, raw_input: &Value) -> (String, Value) {
    // Unwrap Antigravity `call_mcp_tool` wrapper `{ ServerName, ToolName, Arguments }`.
    if raw_name.eq_ignore_ascii_case("call_mcp_tool")
        && let Some(tool_name) = first_str_field(raw_input, &["ToolName", "tool_name", "name"])
    {
        let server_name = first_str_field(raw_input, &["ServerName", "server_name"]);
        let args = raw_input
            .get("Arguments")
            .or_else(|| raw_input.get("arguments"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let unwrapped_name = if tool_name.eq_ignore_ascii_case("subagent") {
            "subagent".to_owned()
        } else if server_name.is_none_or(|s| s.eq_ignore_ascii_case("pigu")) {
            tool_name.to_owned()
        } else if let Some(srv) = server_name {
            format!("{srv}:{tool_name}")
        } else {
            tool_name.to_owned()
        };
        return normalize_native_tool(&unwrapped_name, &args);
    }

    // Unwrap Claude MCP tool naming `mcp__<server>__<tool>`.
    if let Some(rest) = raw_name.strip_prefix("mcp__")
        && let Some((server, tool)) = rest.split_once("__")
        && !tool.is_empty()
    {
        let unwrapped = if tool.eq_ignore_ascii_case("subagent") {
            "subagent".to_owned()
        } else if server.eq_ignore_ascii_case("pigu") {
            tool.to_owned()
        } else {
            format!("{server}:{tool}")
        };
        return normalize_native_tool(&unwrapped, raw_input);
    }

    let lower = raw_name.trim().to_ascii_lowercase();
    match lower.as_str() {
        "bash" | "shell" | "run_command" | "command_execution" | "execute_command" => {
            let cmd = first_str_field(
                raw_input,
                &["command", "CommandLine", "cmd", "script", "input"],
            )
            .map(unwrap_shell_command)
            .unwrap_or_default();
            let mut obj = serde_json::Map::new();
            obj.insert("command".to_owned(), Value::String(cmd));
            if let Some(desc) = first_str_field(raw_input, &["description", "toolSummary"]) {
                obj.insert("description".to_owned(), Value::String(desc.to_owned()));
            }
            ("shell".to_owned(), Value::Object(obj))
        }
        "read" | "read_file" | "view_file" | "view_file_outline" => {
            let mut obj = serde_json::Map::new();
            if let Some(path) = first_str_field(
                raw_input,
                &["path", "file_path", "Path", "AbsolutePath", "filePath"],
            ) {
                obj.insert("path".to_owned(), Value::String(path.to_owned()));
            }
            if let Some(offset) = raw_input
                .get("offset")
                .or_else(|| raw_input.get("StartLine"))
                .and_then(Value::as_u64)
            {
                obj.insert("offset".to_owned(), Value::from(offset));
            }
            if let Some(limit) = raw_input.get("limit").and_then(Value::as_u64) {
                obj.insert("limit".to_owned(), Value::from(limit));
            }
            ("read".to_owned(), Value::Object(obj))
        }
        "edit"
        | "edit_file"
        | "multiedit"
        | "replace_file_content"
        | "multi_replace_file_content"
        | "sed_file" => {
            let mut obj = serde_json::Map::new();
            if let Some(path) = first_str_field(
                raw_input,
                &["path", "file_path", "Path", "TargetFile", "filePath"],
            ) {
                obj.insert("path".to_owned(), Value::String(path.to_owned()));
            }
            if let Some(old_str) = raw_input
                .get("oldString")
                .or_else(|| raw_input.get("old_string"))
                .or_else(|| raw_input.get("Target"))
                .or_else(|| raw_input.get("TargetContent"))
                .and_then(Value::as_str)
            {
                obj.insert("oldString".to_owned(), Value::String(old_str.to_owned()));
            }
            if let Some(new_str) = raw_input
                .get("newString")
                .or_else(|| raw_input.get("new_string"))
                .or_else(|| raw_input.get("Replacement"))
                .or_else(|| raw_input.get("ReplacementContent"))
                .and_then(Value::as_str)
            {
                obj.insert("newString".to_owned(), Value::String(new_str.to_owned()));
            }
            ("edit".to_owned(), Value::Object(obj))
        }
        "write" | "write_file" | "write_to_file" => {
            let mut obj = serde_json::Map::new();
            if let Some(path) = first_str_field(
                raw_input,
                &["path", "file_path", "Path", "TargetFile", "filePath"],
            ) {
                obj.insert("path".to_owned(), Value::String(path.to_owned()));
            }
            if let Some(content) = raw_input
                .get("content")
                .or_else(|| raw_input.get("Content"))
                .or_else(|| raw_input.get("CodeContent"))
                .and_then(Value::as_str)
            {
                obj.insert("content".to_owned(), Value::String(content.to_owned()));
            }
            ("write".to_owned(), Value::Object(obj))
        }
        "grep" | "grep_search" => {
            let mut obj = serde_json::Map::new();
            if let Some(path) = first_str_field(raw_input, &["path", "SearchPath", "directory"]) {
                obj.insert("path".to_owned(), Value::String(path.to_owned()));
            }
            if let Some(pattern) = first_str_field(raw_input, &["pattern", "Query", "query"]) {
                obj.insert("pattern".to_owned(), Value::String(pattern.to_owned()));
            }
            if let Some(inc) = first_str_field(raw_input, &["include", "glob"]) {
                obj.insert("include".to_owned(), Value::String(inc.to_owned()));
            }
            ("grep".to_owned(), Value::Object(obj))
        }
        "glob" | "find_by_name" => {
            let mut obj = serde_json::Map::new();
            if let Some(path) =
                first_str_field(raw_input, &["path", "SearchDirectory", "directory"])
            {
                obj.insert("path".to_owned(), Value::String(path.to_owned()));
            }
            if let Some(pattern) = first_str_field(raw_input, &["pattern", "Pattern"]) {
                obj.insert("pattern".to_owned(), Value::String(pattern.to_owned()));
            }
            ("glob".to_owned(), Value::Object(obj))
        }
        "list" | "ls" | "list_dir" => {
            let mut obj = serde_json::Map::new();
            if let Some(path) = first_str_field(raw_input, &["path", "DirectoryPath", "directory"])
            {
                obj.insert("path".to_owned(), Value::String(path.to_owned()));
            }
            ("list".to_owned(), Value::Object(obj))
        }
        "websearch" | "web_search" | "search_web" => {
            let mut obj = serde_json::Map::new();
            if let Some(query) = first_str_field(raw_input, &["query", "Query", "q"]) {
                obj.insert("query".to_owned(), Value::String(query.to_owned()));
            }
            ("websearch".to_owned(), Value::Object(obj))
        }
        "webfetch" | "web_fetch" | "read_url_content" => {
            let mut obj = serde_json::Map::new();
            if let Some(url) = first_str_field(raw_input, &["url", "Url"]) {
                obj.insert("url".to_owned(), Value::String(url.to_owned()));
            }
            ("webfetch".to_owned(), Value::Object(obj))
        }
        "skill" => {
            let mut obj = serde_json::Map::new();
            if let Some(name) = first_str_field(raw_input, &["name", "skill"]) {
                obj.insert("name".to_owned(), Value::String(name.to_owned()));
            }
            ("skill".to_owned(), Value::Object(obj))
        }
        "subagent" | "task" | "agent" | "invoke_subagent" => {
            let mut obj = serde_json::Map::new();
            if let Some(agent) = first_str_field(
                raw_input,
                &["agent", "subagent_type", "TypeName", "Role", "role"],
            ) {
                obj.insert("agent".to_owned(), Value::String(agent.to_owned()));
            }
            if let Some(desc) =
                first_str_field(raw_input, &["description", "Role", "title", "agent"])
            {
                obj.insert("description".to_owned(), Value::String(desc.to_owned()));
            }
            if let Some(prompt) = first_str_field(raw_input, &["prompt", "Prompt"]) {
                obj.insert("prompt".to_owned(), Value::String(prompt.to_owned()));
            }
            if let Some(sid) = first_str_field(raw_input, &["sessionID", "session_id"]) {
                obj.insert("sessionID".to_owned(), Value::String(sid.to_owned()));
            }
            ("subagent".to_owned(), Value::Object(obj))
        }
        "todowrite" | "todo_write" | "todo_list" | "update_steps" | "update_plan" => {
            let todos = normalize_todos_value(raw_input, false);
            ("todowrite".to_owned(), json!({ "todos": todos }))
        }
        _ => (
            raw_name.trim().to_owned(),
            if raw_input.is_object() {
                raw_input.clone()
            } else {
                json!({})
            },
        ),
    }
}

fn extract_tool_text_output(val: &Value) -> String {
    let raw = match val {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(arr) => arr
            .iter()
            .filter_map(|part| {
                part.get("text")
                    .and_then(Value::as_str)
                    .or_else(|| part.as_str())
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(map) => {
            if let Some(content) = map.get("content") {
                extract_tool_text_output(content)
            } else if let Some(out) = map
                .get("output")
                .or_else(|| map.get("text"))
                .or_else(|| map.get("stdout"))
                .and_then(Value::as_str)
            {
                out.to_owned()
            } else {
                serde_json::to_string_pretty(val).unwrap_or_default()
            }
        }
        other => other.to_string(),
    };
    truncate_utf8(&raw, MAX_NATIVE_TOOL_OUTPUT_BYTES)
}

fn extract_subagent_session_id(output: &str, raw_result: Option<&Value>) -> Option<String> {
    if let Some(res) = raw_result
        && let Some(sid) = res
            .get("sessionID")
            .or_else(|| res.get("metadata").and_then(|m| m.get("sessionID")))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    {
        return Some(sid.to_owned());
    }
    if let Ok(parsed) = serde_json::from_str::<Value>(output.trim())
        && let Some(sid) = parsed
            .get("sessionID")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    {
        return Some(sid.to_owned());
    }
    None
}

fn build_settled_tool_metadata(
    tool_name: &str,
    input: &Value,
    output: &str,
    raw_result: Option<&Value>,
    extra: Option<(&str, Value)>,
) -> Value {
    let mut map = serde_json::Map::new();
    if tool_name == "shell" {
        map.insert("status".to_owned(), Value::String("exited".to_owned()));
        if let Some(cmd) = input.get("command").and_then(Value::as_str) {
            map.insert("command".to_owned(), Value::String(cmd.to_owned()));
        }
    } else if tool_name == "subagent" {
        if let Some(sid) = extract_subagent_session_id(output, raw_result) {
            map.insert("sessionID".to_owned(), Value::String(sid));
        }
    } else if tool_name == "todowrite"
        && let Some(todos) = input.get("todos")
    {
        map.insert("todos".to_owned(), todos.clone());
    }
    if let Some((k, v)) = extra {
        map.insert(k.to_owned(), v);
    }
    Value::Object(map)
}

fn count_unified_diff_lines(patch: &str) -> (usize, usize) {
    let mut additions = 0usize;
    let mut deletions = 0usize;
    for line in patch.lines() {
        if line.starts_with('+') && !line.starts_with("+++") {
            additions += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            deletions += 1;
        }
    }
    (additions, deletions)
}

async fn build_codex_file_change_payload(
    cwd: &Path,
    item: &Value,
) -> (String, Value, String, Value) {
    let changes = item
        .get("changes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut diffs = Vec::new();
    let mut summary_lines = Vec::new();
    let mut paths = Vec::new();

    for ch in &changes {
        let Some(raw_path) = ch.get("path").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if raw_path.is_empty() {
            continue;
        }
        let kind = ch
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("update")
            .to_ascii_lowercase();
        let (status, symbol) = match kind.as_str() {
            "add" | "added" | "create" | "created" => ("added", "+"),
            "delete" | "deleted" | "remove" | "removed" => ("deleted", "-"),
            _ => ("modified", "~"),
        };
        let display_path = Path::new(raw_path)
            .strip_prefix(cwd)
            .map_or_else(|_| raw_path.to_owned(), |p| p.display().to_string());
        paths.push(display_path.clone());
        summary_lines.push(format!("{symbol} {display_path}"));

        // Attempt real unified diff from git, or synthesize an added-file diff when small.
        let mut patch_str = String::new();
        if !cwd.as_os_str().is_empty()
            && let Ok(out) = Command::new("git")
                .args(["diff", "--no-color", "--", raw_path])
                .current_dir(cwd)
                .output()
                .await
            && out.status.success()
        {
            patch_str = String::from_utf8_lossy(&out.stdout).into_owned();
        }
        if patch_str.trim().is_empty() && status == "added" {
            let full = if Path::new(raw_path).is_absolute() {
                PathBuf::from(raw_path)
            } else {
                cwd.join(raw_path)
            };
            if let Ok(meta) = tokio::fs::metadata(&full).await
                && meta.len() <= MAX_SYNTHETIC_DIFF_FILE_BYTES
                && let Ok(text) = tokio::fs::read_to_string(&full).await
            {
                let lines: Vec<&str> = text.lines().collect();
                if !lines.is_empty() {
                    let mut synth = format!(
                        "--- /dev/null\n+++ b/{display_path}\n@@ -0,0 +1,{} @@\n",
                        lines.len()
                    );
                    for l in lines {
                        synth.push('+');
                        synth.push_str(l);
                        synth.push('\n');
                    }
                    patch_str = synth;
                }
            }
        }
        let (additions, deletions) = count_unified_diff_lines(&patch_str);
        if additions > 0 || deletions > 0 {
            diffs.push(json!({
                "file": display_path,
                "patch": truncate_utf8(&patch_str, MAX_NATIVE_TOOL_OUTPUT_BYTES),
                "additions": additions,
                "deletions": deletions,
                "status": status,
            }));
        }
    }

    let summary_text = summary_lines.join("\n");
    if !diffs.is_empty() {
        return (
            "patch".to_owned(),
            json!({ "files": paths }),
            summary_text,
            json!({ "files": diffs }),
        );
    }
    let first_path = paths.first().cloned().unwrap_or_default();
    let desc = if paths.len() == 1 {
        first_path.clone()
    } else {
        format!("{} file(s) changed", paths.len())
    };
    (
        "file_change".to_owned(),
        json!({ "description": desc, "path": first_path }),
        summary_text,
        json!({ "changes": changes }),
    )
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

    // Capture upstream native session / thread / conversation IDs for future resume unless this
    // step is an ephemeral subcommand (e.g. `codex exec review --ephemeral`).
    if !state.preserve_session_id {
        for key in [
            "session_id",
            "sessionId",
            "sessionID",
            "thread_id",
            "conversation_id",
        ] {
            if let Some(sid) = row.get(key).and_then(Value::as_str)
                && !sid.is_empty()
            {
                let _ = tx
                    .send(Ok(StreamChunk::NativeSessionId(sid.to_owned())))
                    .await;
                break;
            }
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
                "tool_call" => {
                    let id = first_str_field(&row, &["callId", "id"])
                        .unwrap_or("dsh_tool")
                        .to_owned();
                    let raw_name = first_str_field(&row, &["tool", "name"]).unwrap_or("tool");
                    let raw_input = row.get("input").cloned().unwrap_or_else(|| json!({}));
                    let (norm_name, norm_input) = normalize_native_tool(raw_name, &raw_input);
                    state
                        .active_tools
                        .insert(id.clone(), (norm_name.clone(), norm_input.clone()));
                    let _ = tx
                        .send(Ok(StreamChunk::NativeToolStart {
                            id,
                            name: norm_name,
                            input: norm_input,
                            metadata: json!({ "provider": "deepseek-harness" }),
                        }))
                        .await;
                }
                "tool_result" => {
                    let id = first_str_field(&row, &["callId", "id"])
                        .unwrap_or("dsh_tool")
                        .to_owned();
                    let (norm_name, norm_input) = state
                        .active_tools
                        .remove(&id)
                        .unwrap_or_else(|| ("tool".to_owned(), json!({})));
                    let output = row
                        .get("result")
                        .or_else(|| row.get("output"))
                        .map(extract_tool_text_output)
                        .unwrap_or_default();
                    let is_err = matches!(
                        row.get("status").and_then(Value::as_str),
                        Some("error" | "failed")
                    ) || row.get("is_error").and_then(Value::as_bool) == Some(true);
                    let error = if is_err {
                        Some(if output.trim().is_empty() {
                            "Tool execution failed".to_owned()
                        } else {
                            output.clone()
                        })
                    } else {
                        None
                    };
                    let metadata = build_settled_tool_metadata(
                        &norm_name,
                        &norm_input,
                        &output,
                        row.get("result"),
                        Some(("provider", Value::String("deepseek-harness".to_owned()))),
                    );
                    let _ = tx
                        .send(Ok(StreamChunk::NativeToolFinish {
                            id,
                            name: norm_name,
                            input: norm_input,
                            output,
                            metadata,
                            error,
                        }))
                        .await;
                }
                "final" => {
                    if !state.emitted_text
                        && let Some(t) = row.get("text").and_then(Value::as_str)
                        && !t.trim().is_empty()
                    {
                        state.emitted_text = true;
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
            parse_codex_json_line(&row, state, tx).await;
        }
        ExternalSourceApp::Agy => {
            parse_agy_json_line(&row, state, tx).await;
        }
        _ => {
            parse_claude_or_generic_json_line(engine, &row, state, tx).await;
        }
    }
}

async fn parse_codex_json_line(
    row: &Value,
    state: &mut CliStreamParseState,
    tx: &mpsc::Sender<ProviderResult<StreamChunk>>,
) {
    let kind = row.get("type").and_then(Value::as_str).unwrap_or_default();
    if matches!(kind, "item.started" | "item.updated" | "item.completed")
        && let Some(item) = row.get("item")
    {
        let item_type = item.get("type").and_then(Value::as_str).unwrap_or_default();
        let item_id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("codex_item")
            .to_owned();

        match item_type {
            "agent_message" if kind == "item.completed" => {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    if !text.trim().is_empty() {
                        state.emitted_text = true;
                    }
                    let _ = tx.send(Ok(StreamChunk::TextDelta(text.to_owned()))).await;
                }
            }
            "reasoning" if kind == "item.completed" => {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    let _ = tx
                        .send(Ok(StreamChunk::ReasoningDelta(text.to_owned())))
                        .await;
                }
            }
            "command_execution" => {
                let raw_cmd = item
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let cmd = unwrap_shell_command(raw_cmd);
                let input = json!({ "command": cmd });
                if kind == "item.completed" {
                    let output = item
                        .get("aggregated_output")
                        .and_then(Value::as_str)
                        .map(|s| truncate_utf8(s, MAX_NATIVE_TOOL_OUTPUT_BYTES))
                        .unwrap_or_default();
                    let exit_code = item.get("exit_code").and_then(Value::as_i64);
                    let failed = item.get("status").and_then(Value::as_str) == Some("failed");
                    let mut meta = json!({
                        "status": "exited",
                        "command": cmd,
                        "provider": "codex",
                    });
                    if let Some(code) = exit_code
                        && let Some(obj) = meta.as_object_mut()
                    {
                        obj.insert("exit".to_owned(), Value::from(code));
                    }
                    // Keep output expandable inside the Shell card when output is present; only
                    // surface an error card if execution failed with no stdout/stderr.
                    let error = if failed && output.trim().is_empty() {
                        Some(exit_code.map_or_else(
                            || "Command execution failed".to_owned(),
                            |c| format!("Command exited with code {c}"),
                        ))
                    } else {
                        None
                    };
                    let _ = tx
                        .send(Ok(StreamChunk::NativeToolFinish {
                            id: item_id,
                            name: "shell".to_owned(),
                            input,
                            output,
                            metadata: meta,
                            error,
                        }))
                        .await;
                } else {
                    let _ = tx
                        .send(Ok(StreamChunk::NativeToolStart {
                            id: item_id,
                            name: "shell".to_owned(),
                            input,
                            metadata: json!({ "command": cmd, "provider": "codex" }),
                        }))
                        .await;
                }
            }
            "file_change" => {
                if kind == "item.completed" {
                    let (name, input, output, metadata) =
                        build_codex_file_change_payload(&state.cwd, item).await;
                    let error = if item.get("status").and_then(Value::as_str) == Some("failed") {
                        Some("File change failed".to_owned())
                    } else {
                        None
                    };
                    let _ = tx
                        .send(Ok(StreamChunk::NativeToolFinish {
                            id: item_id,
                            name,
                            input,
                            output,
                            metadata,
                            error,
                        }))
                        .await;
                } else {
                    let first_path = item
                        .get("changes")
                        .and_then(Value::as_array)
                        .and_then(|arr| arr.first())
                        .and_then(|c| c.get("path"))
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let _ = tx
                        .send(Ok(StreamChunk::NativeToolStart {
                            id: item_id,
                            name: "patch".to_owned(),
                            input: json!({ "path": first_path }),
                            metadata: json!({ "provider": "codex" }),
                        }))
                        .await;
                }
            }
            "mcp_tool_call" => {
                let server = item
                    .get("server")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let tool = item.get("tool").and_then(Value::as_str).unwrap_or("mcp");
                let raw_name = if tool.eq_ignore_ascii_case("subagent")
                    || server.is_empty()
                    || server.eq_ignore_ascii_case("pigu")
                {
                    tool.to_owned()
                } else {
                    format!("{server}:{tool}")
                };
                let raw_args = item.get("arguments").cloned().unwrap_or_else(|| json!({}));
                let (norm_name, norm_input) = normalize_native_tool(&raw_name, &raw_args);
                if kind == "item.completed" {
                    let output = item
                        .get("result")
                        .map(extract_tool_text_output)
                        .unwrap_or_default();
                    let err_msg = item
                        .get("error")
                        .filter(|v| !v.is_null())
                        .map(|e| {
                            e.get("message")
                                .and_then(Value::as_str)
                                .map_or_else(|| extract_tool_text_output(e), ToOwned::to_owned)
                        })
                        .or_else(|| {
                            (item.get("status").and_then(Value::as_str) == Some("failed"))
                                .then(|| "MCP tool call failed".to_owned())
                        });
                    let metadata = build_settled_tool_metadata(
                        &norm_name,
                        &norm_input,
                        &output,
                        item.get("result"),
                        Some(("server", Value::String(server.to_owned()))),
                    );
                    let _ = tx
                        .send(Ok(StreamChunk::NativeToolFinish {
                            id: item_id,
                            name: norm_name,
                            input: norm_input,
                            output,
                            metadata,
                            error: err_msg,
                        }))
                        .await;
                } else {
                    let _ = tx
                        .send(Ok(StreamChunk::NativeToolStart {
                            id: item_id,
                            name: norm_name,
                            input: norm_input,
                            metadata: json!({ "server": server, "provider": "codex" }),
                        }))
                        .await;
                }
            }
            "web_search" => {
                let query = item
                    .get("query")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let input = json!({ "query": query });
                if kind == "item.completed" {
                    let output = item
                        .get("results")
                        .or_else(|| item.get("result"))
                        .map(extract_tool_text_output)
                        .unwrap_or_default();
                    let _ = tx
                        .send(Ok(StreamChunk::NativeToolFinish {
                            id: item_id,
                            name: "websearch".to_owned(),
                            input,
                            output,
                            metadata: json!({ "provider": "codex" }),
                            error: None,
                        }))
                        .await;
                } else {
                    let _ = tx
                        .send(Ok(StreamChunk::NativeToolStart {
                            id: item_id,
                            name: "websearch".to_owned(),
                            input,
                            metadata: json!({ "provider": "codex" }),
                        }))
                        .await;
                }
            }
            "todo_list" => {
                let todos = normalize_todos_value(item, kind != "item.completed");
                if !todos.is_empty() {
                    state.todo_seq = state.todo_seq.saturating_add(1);
                    let todo_id = format!("{item_id}_t{}", state.todo_seq);
                    let _ = tx
                        .send(Ok(StreamChunk::NativeToolFinish {
                            id: todo_id,
                            name: "todowrite".to_owned(),
                            input: json!({ "todos": todos }),
                            output: String::new(),
                            metadata: json!({ "todos": todos, "provider": "codex" }),
                            error: None,
                        }))
                        .await;
                }
            }
            _ => {}
        }
        return;
    }

    if kind == "turn.failed" || kind == "error" {
        state.had_error = true;
        if let Some(msg) = row
            .get("error")
            .and_then(|e| e.get("message").or(Some(e)))
            .or_else(|| row.get("message"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            state.error_message = Some(msg.to_owned());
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
                && let Some(raw_name) = step
                    .get("tool_name")
                    .or_else(|| step.get("tool_info").and_then(|ti| ti.get("name")))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            {
                let step_idx = step.get("step_index").and_then(Value::as_u64).unwrap_or(0);
                let tool_id = format!("agy_step_{step_idx}");
                let step_state = step
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let raw_params = step
                    .get("tool_info")
                    .and_then(|ti| ti.get("parameters"))
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let (norm_name, norm_input) = normalize_native_tool(raw_name, &raw_params);
                if step_state == "ACTIVE" {
                    state
                        .active_tools
                        .insert(tool_id.clone(), (norm_name.clone(), norm_input.clone()));
                    let _ = tx
                        .send(Ok(StreamChunk::NativeToolStart {
                            id: tool_id,
                            name: norm_name,
                            input: norm_input,
                            metadata: json!({ "provider": "antigravity" }),
                        }))
                        .await;
                } else if matches!(step_state, "DONE" | "ERROR" | "FAILED" | "CANCELED") {
                    let (final_name, final_input) = state
                        .active_tools
                        .remove(&tool_id)
                        .unwrap_or((norm_name, norm_input));
                    let output = step
                        .get("tool_info")
                        .and_then(|ti| ti.get("output"))
                        .map(extract_tool_text_output)
                        .unwrap_or_default();
                    let error = if matches!(step_state, "ERROR" | "FAILED" | "CANCELED") {
                        Some(
                            step.get("error")
                                .and_then(Value::as_str)
                                .map(ToOwned::to_owned)
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or_else(|| {
                                    if output.trim().is_empty() {
                                        format!("Tool ended with state {step_state}")
                                    } else {
                                        output.clone()
                                    }
                                }),
                        )
                    } else {
                        None
                    };
                    let metadata = build_settled_tool_metadata(
                        &final_name,
                        &final_input,
                        &output,
                        step.get("tool_info").and_then(|ti| ti.get("output")),
                        Some(("provider", Value::String("antigravity".to_owned()))),
                    );
                    let _ = tx
                        .send(Ok(StreamChunk::NativeToolFinish {
                            id: tool_id,
                            name: final_name,
                            input: final_input,
                            output,
                            metadata,
                            error,
                        }))
                        .await;
                }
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

    // OpenCode `run --format json` text and tool_use part events
    if engine == ExternalSourceApp::OpenCode {
        if row_type == "text"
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
        if row_type == "tool_use"
            && let Some(part) = row.get("part")
        {
            let id = first_str_field(part, &["callID", "id"])
                .unwrap_or("opencode_tool")
                .to_owned();
            let raw_name = first_str_field(part, &["tool", "name"]).unwrap_or("tool");
            let tool_state = part.get("state").unwrap_or(part);
            let raw_input = tool_state
                .get("input")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let (norm_name, norm_input) = normalize_native_tool(raw_name, &raw_input);
            let status = tool_state
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if status == "running" {
                let _ = tx
                    .send(Ok(StreamChunk::NativeToolStart {
                        id,
                        name: norm_name,
                        input: norm_input,
                        metadata: json!({ "provider": "opencode" }),
                    }))
                    .await;
                return;
            }
            if matches!(status, "completed" | "error") {
                let output = tool_state
                    .get("output")
                    .map(extract_tool_text_output)
                    .unwrap_or_default();
                let error = (status == "error").then(|| {
                    tool_state
                        .get("error")
                        .and_then(Value::as_str)
                        .map_or_else(|| "Tool failed".to_owned(), ToOwned::to_owned)
                });
                let metadata = build_settled_tool_metadata(
                    &norm_name,
                    &norm_input,
                    &output,
                    tool_state.get("metadata"),
                    Some(("provider", Value::String("opencode".to_owned()))),
                );
                let _ = tx
                    .send(Ok(StreamChunk::NativeToolFinish {
                        id,
                        name: norm_name,
                        input: norm_input,
                        output,
                        metadata,
                        error,
                    }))
                    .await;
                return;
            }
        }
    }

    // Claude `user` message carrying settled `tool_result` blocks
    if row_type == "user"
        && row.get("parent_tool_use_id").is_none_or(Value::is_null)
        && let Some(arr) = row
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
    {
        for part in arr {
            if part.get("type").and_then(Value::as_str) != Some("tool_result") {
                continue;
            }
            let Some(tool_id) = part
                .get("tool_use_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let (norm_name, norm_input) = state
                .active_tools
                .remove(tool_id)
                .unwrap_or_else(|| ("tool".to_owned(), json!({})));
            let output = part
                .get("content")
                .map(extract_tool_text_output)
                .unwrap_or_default();
            let is_err = part.get("is_error").and_then(Value::as_bool) == Some(true);
            let error = is_err.then(|| {
                if output.trim().is_empty() {
                    "Tool execution failed".to_owned()
                } else {
                    output.clone()
                }
            });
            let metadata = build_settled_tool_metadata(
                &norm_name,
                &norm_input,
                &output,
                row.get("tool_use_result"),
                Some(("provider", Value::String(engine.as_str().to_owned()))),
            );
            let _ = tx
                .send(Ok(StreamChunk::NativeToolFinish {
                    id: tool_id.to_owned(),
                    name: norm_name,
                    input: norm_input,
                    output,
                    metadata,
                    error,
                }))
                .await;
        }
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

    // Claude / Cursor `assistant` message block (ignore internal subagent frames whose
    // parent_tool_use_id is non-null so subagent output/tools never leak into the parent turn).
    if let Some(msg) = row.get("message") {
        if row.get("parent_tool_use_id").is_some_and(|v| !v.is_null()) {
            return;
        }
        if let Some(usage) = msg.get("usage").and_then(Value::as_object) {
            emit_usage_from_camel_or_snake(usage, tx).await;
        }
        let msg_id = msg.get("id").and_then(Value::as_str).unwrap_or_default();
        let already_streamed = !msg_id.is_empty() && state.streamed_message_ids.contains(msg_id);
        if let Some(arr) = msg.get("content").and_then(Value::as_array) {
            for part in arr {
                let ptype = part.get("type").and_then(Value::as_str).unwrap_or_default();
                if ptype == "tool_use"
                    && let Some(raw_name) = part
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                {
                    let tool_id = part
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("claude_tool")
                        .to_owned();
                    let raw_input = part.get("input").cloned().unwrap_or_else(|| json!({}));
                    let (norm_name, norm_input) = normalize_native_tool(raw_name, &raw_input);
                    state
                        .active_tools
                        .insert(tool_id.clone(), (norm_name.clone(), norm_input.clone()));
                    let _ = tx
                        .send(Ok(StreamChunk::NativeToolStart {
                            id: tool_id,
                            name: norm_name,
                            input: norm_input,
                            metadata: json!({ "provider": engine.as_str() }),
                        }))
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
        let logs_dir = root.join(session_id).join(".system_generated").join("logs");
        // Prefer untruncated `transcript_full.jsonl` so long CHECKPOINT summaries are never clipped.
        for file_name in ["transcript_full.jsonl", "transcript.jsonl"] {
            let candidate = logs_dir.join(file_name);
            if candidate.is_file() {
                return Some(candidate);
            }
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

    let mut cmd = build_platform_cli_command(binary_path, &args);
    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    apply_cli_runtime_env(&mut cmd, Some(home_dir));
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
    let mut expanded_compact = false;
    let mut checkpoint_done = false;
    let mut result_succeeded = false;
    let mut result_failed = false;
    let mut streamed_text = String::new();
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
        match row.get("event").and_then(Value::as_str).unwrap_or_default() {
            "init" => {
                if let Some(cmds) = row
                    .get("init")
                    .and_then(|i| i.get("expanded_commands"))
                    .and_then(Value::as_array)
                {
                    expanded_compact = cmds.iter().any(|c| {
                        c.get("name")
                            .and_then(Value::as_str)
                            .is_some_and(|n| n.eq_ignore_ascii_case("compact"))
                    });
                }
            }
            "step_update" => {
                if let Some(step) = row.get("step_update") {
                    if step.get("step_type").and_then(Value::as_str) == Some("checkpoint")
                        && step.get("state").and_then(Value::as_str) == Some("DONE")
                    {
                        checkpoint_done = true;
                        if let Some(u) = step.get("usage").and_then(Value::as_object) {
                            usage = parse_usage_map(u);
                        }
                    }
                    if let Some(delta) = step
                        .get("text_delta")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        streamed_text.push_str(delta);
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
                    if let Some(resp) = res
                        .get("response")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        resp.clone_into(&mut result_text);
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
    let final_response = if !result_text.is_empty() {
        Some(result_text)
    } else if !streamed_text.trim().is_empty() {
        Some(streamed_text.trim().to_owned())
    } else {
        None
    };

    if !(checkpoint_done
        || (result_succeeded
            && (wrote_new_checkpoint || expanded_compact || final_response.is_some())))
    {
        return Ok(None);
    }

    let summary = if checkpoint_done || wrote_new_checkpoint {
        extracted
            .or(final_response)
            .unwrap_or_else(|| format!("[Antigravity 原生上下文压缩已完成 · 会话 {session_id}]"))
    } else {
        final_response
            .or(extracted)
            .unwrap_or_else(|| format!("[Antigravity 原生上下文压缩已完成 · 会话 {session_id}]"))
    };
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

    let mut cmd = build_platform_cli_command(binary_path, &args);
    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    apply_cli_runtime_env(&mut cmd, Some(home_dir));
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

    let mut cmd = build_platform_cli_command(binary_path, &args);
    cmd.current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    apply_cli_runtime_env(&mut cmd, None);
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
            &NativeCliInvocationOptions {
                mcp_url: Some("http://127.0.0.1:9999/mcp/tok"),
                claude_mcp_config: Some(&claude_cfg),
                claude_append_system: Some("# Pigu Persistent Memories\n- Always use Rust"),
                image_paths: &[],
                plan_mode: false,
                ..NativeCliInvocationOptions::default()
            },
        );
        assert!(claude.json_lines);
        assert!(claude.args.contains(&"--resume".to_owned()));
        assert!(claude.args.contains(&"sess-1".to_owned()));
        assert!(claude.args.contains(&"--effort".to_owned()));
        assert!(claude.args.contains(&"--mcp-config".to_owned()));
        assert!(claude.args.contains(&"/tmp/pigu-mcp.json".to_owned()));
        assert!(claude.args.contains(&"--append-system-prompt".to_owned()));
        assert!(
            claude
                .args
                .contains(&"--dangerously-skip-permissions".to_owned())
        );

        let codex_img = vec![PathBuf::from("/tmp/shot.png")];
        let codex = build_cli_invocation(
            ExternalSourceApp::Codex,
            "fix test",
            Some("gpt-5.4"),
            Some("medium"),
            None,
            &NativeCliInvocationOptions {
                mcp_url: Some("http://127.0.0.1:9999/mcp/tok"),
                image_paths: &codex_img,
                ..NativeCliInvocationOptions::default()
            },
        );
        assert!(codex.json_lines);
        assert_eq!(codex.stdin_payload.as_deref(), Some("fix test"));
        assert!(codex.args.contains(&"exec".to_owned()));
        assert!(codex.args.contains(&"--json".to_owned()));
        assert!(codex.args.contains(&"--image=/tmp/shot.png".to_owned()));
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
            &NativeCliInvocationOptions::default(),
        );
        assert!(agy.args.contains(&"--conversation".to_owned()));
        assert!(agy.args.contains(&"conv-9".to_owned()));

        let dsh = build_cli_invocation(
            ExternalSourceApp::DeepSeekHarness,
            "audit",
            None,
            None,
            None,
            &NativeCliInvocationOptions::default(),
        );
        assert!(dsh.args.contains(&"headless".to_owned()));
        assert!(dsh.args.contains(&"--json".to_owned()));
    }

    #[test]
    fn enforces_plan_mode_and_forwards_images_memories_and_ide_context() {
        let plan_opts = NativeCliInvocationOptions {
            plan_mode: true,
            ..NativeCliInvocationOptions::default()
        };
        let claude_plan = build_cli_invocation(
            ExternalSourceApp::Claude,
            "design auth",
            None,
            None,
            None,
            &plan_opts,
        );
        assert!(claude_plan.args.contains(&"--permission-mode".to_owned()));
        assert!(claude_plan.args.contains(&"plan".to_owned()));
        assert!(
            !claude_plan
                .args
                .contains(&"--dangerously-skip-permissions".to_owned())
        );

        let agy_plan = build_cli_invocation(
            ExternalSourceApp::Agy,
            "design auth",
            None,
            None,
            None,
            &plan_opts,
        );
        assert!(agy_plan.args.contains(&"--mode".to_owned()));
        assert!(agy_plan.args.contains(&"plan".to_owned()));
        assert!(
            !agy_plan
                .args
                .contains(&"--dangerously-skip-permissions".to_owned())
        );

        let codex_plan_new = build_cli_invocation(
            ExternalSourceApp::Codex,
            "design auth",
            None,
            None,
            None,
            &plan_opts,
        );
        assert!(codex_plan_new.args.contains(&"--sandbox".to_owned()));
        assert!(codex_plan_new.args.contains(&"read-only".to_owned()));
        assert!(
            !codex_plan_new
                .args
                .contains(&"--dangerously-bypass-approvals-and-sandbox".to_owned())
        );

        let codex_plan_resume = build_cli_invocation(
            ExternalSourceApp::Codex,
            "refine plan",
            None,
            None,
            Some("tid-1"),
            &plan_opts,
        );
        assert!(
            codex_plan_resume
                .args
                .contains(&"sandbox_mode=\"read-only\"".to_owned())
        );
        assert!(
            !codex_plan_resume
                .args
                .contains(&"--dangerously-bypass-approvals-and-sandbox".to_owned())
        );

        // Non-Claude CLIs receive memories (first turn), IDE context (every turn), and image paths.
        let ctx = NativeCliContext {
            plan_mode: true,
            memories: Some("# Pigu Persistent Memories\n- Prefer pure Rust".to_owned()),
            ide_context: Some("# Active VS Code Context\nFile: src/lib.rs".to_owned()),
        };
        let imgs = vec![(
            PathBuf::from("/tmp/pigu-img-test.png"),
            "image/png".to_owned(),
        )];
        let agy_prompt = format_cli_prompt(
            ExternalSourceApp::Agy,
            "what is in this screenshot?",
            None,
            None,
            Some(&ctx),
            &imgs,
        );
        assert!(agy_prompt.contains("<pigu_memories>"));
        assert!(agy_prompt.contains("<ide_context>"));
        assert!(agy_prompt.contains("<attached_images>"));
        assert!(agy_prompt.contains("/tmp/pigu-img-test.png"));
        // Agy uses native `--mode plan` so it does not duplicate `<execution_mode>`.
        assert!(!agy_prompt.contains("<execution_mode>"));

        // Follow-up turn on existing native thread skips memories but keeps live IDE context.
        let agy_followup = format_cli_prompt(
            ExternalSourceApp::Agy,
            "check current selection",
            Some("conv-1"),
            None,
            Some(&ctx),
            &[],
        );
        assert!(!agy_followup.contains("<pigu_memories>"));
        assert!(agy_followup.contains("<ide_context>"));

        // Codex gets `<execution_mode>` in plan mode and attaches images via `--image=`, not text block.
        let codex_prompt = format_cli_prompt(
            ExternalSourceApp::Codex,
            "inspect",
            None,
            None,
            Some(&ctx),
            &imgs,
        );
        assert!(codex_prompt.contains("<execution_mode>"));
        assert!(!codex_prompt.contains("<attached_images>"));

        // Materialize a real base64 1x1 PNG and verify automatic RAII cleanup on drop.
        let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        let req = ChatRequest {
            model: pigu_schema::provider::ModelRef {
                id: "codex/gpt-6.2-sol".to_owned(),
                provider_id: "local".to_owned(),
                variant: None,
            },
            system: Vec::new(),
            messages: vec![ChatMessage::User(vec![UserContentPart::ImageBase64 {
                mime: "image/png".to_owned(),
                data: png_b64.to_owned(),
            }])],
            tools: Vec::new(),
            max_tokens: None,
            temperature: None,
            response_format: None,
            cwd: PathBuf::from("/tmp"),
            session_id: "ses_img".to_owned(),
            native_session_id: None,
            mcp_bridge: None,
            native_context: None,
        };
        let temp_path = {
            let guards = materialize_latest_user_images(&req);
            assert_eq!(guards.len(), 1);
            assert!(guards[0].0.0.is_file());
            guards[0].0.0.clone()
        };
        assert!(!temp_path.exists(), "temp image must be cleaned up on drop");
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
        let mut native_tool_names = Vec::new();
        while let Some(Ok(chunk)) = rx.recv().await {
            match chunk {
                StreamChunk::TextDelta(t) => text.push_str(&t),
                StreamChunk::ReasoningDelta(r) => reasoning.push_str(&r),
                StreamChunk::NativeSessionId(s) => sid = s,
                StreamChunk::Usage(u) => tokens = u,
                StreamChunk::NativeToolStart { name, .. } => native_tool_names.push(name),
                _ => {}
            }
        }
        assert_eq!(sid, "conv-agy-1");
        assert_eq!(text, "Hello world");
        assert_eq!(native_tool_names, vec!["shell"]);
        assert!(reasoning.contains("checking"));
        assert_eq!(tokens.input, 100);
        assert_eq!(tokens.output, 20);
        assert_eq!(tokens.reasoning, 15);
        assert_eq!(tokens.cache.read, 50);
    }

    #[tokio::test]
    async fn parses_native_tool_cards_across_codex_claude_agy_and_dsh() {
        // 1. Codex: command_execution (unwrapped shell), mcp_tool_call (subagent), web_search, todo_list
        let (tx, mut rx) = mpsc::channel(32);
        let mut st = CliStreamParseState::default();
        parse_cli_json_line(
            ExternalSourceApp::Codex,
            r#"{"type":"item.started","item":{"id":"item_1","type":"command_execution","command":"/bin/zsh -lc 'echo HI_CODEX'","aggregated_output":"","exit_code":null,"status":"in_progress"}}"#,
            &mut st,
            &tx,
        )
        .await;
        parse_cli_json_line(
            ExternalSourceApp::Codex,
            r#"{"type":"item.completed","item":{"id":"item_1","type":"command_execution","command":"/bin/zsh -lc 'echo HI_CODEX'","aggregated_output":"HI_CODEX\n","exit_code":0,"status":"completed"}}"#,
            &mut st,
            &tx,
        )
        .await;
        parse_cli_json_line(
            ExternalSourceApp::Codex,
            r#"{"type":"item.completed","item":{"id":"item_2","type":"mcp_tool_call","server":"pigu","tool":"subagent","arguments":{"agent":"explore","description":"Read README"},"result":{"content":[{"type":"text","text":"{\"sessionID\":\"ses_child_1\",\"output\":\"ORION\"}"}]},"status":"completed"}}"#,
            &mut st,
            &tx,
        )
        .await;
        parse_cli_json_line(
            ExternalSourceApp::Codex,
            r#"{"type":"item.updated","item":{"id":"item_3","type":"todo_list","items":[{"text":"Inspect code","completed":true},{"text":"Run tests","completed":false}]}}"#,
            &mut st,
            &tx,
        )
        .await;
        drop(tx);
        let mut codex_chunks = Vec::new();
        while let Some(Ok(c)) = rx.recv().await {
            codex_chunks.push(c);
        }
        assert!(codex_chunks.iter().any(|c| matches!(
            c,
            StreamChunk::NativeToolStart { name, input, .. }
            if name == "shell" && input["command"] == "echo HI_CODEX"
        )));
        assert!(codex_chunks.iter().any(|c| matches!(
            c,
            StreamChunk::NativeToolFinish { name, output, metadata, .. }
            if name == "shell" && output == "HI_CODEX\n" && metadata["exit"] == 0
        )));
        assert!(codex_chunks.iter().any(|c| matches!(
            c,
            StreamChunk::NativeToolFinish { name, metadata, .. }
            if name == "subagent" && metadata["sessionID"] == "ses_child_1"
        )));
        assert!(codex_chunks.iter().any(|c| matches!(
            c,
            StreamChunk::NativeToolFinish { name, input, .. }
            if name == "todowrite" && input["todos"][0]["status"] == "completed" && input["todos"][1]["status"] == "in_progress"
        )));

        // 2. Claude: Read + Bash tool_use paired with user tool_result
        let (tx, mut rx) = mpsc::channel(16);
        let mut st = CliStreamParseState::default();
        parse_cli_json_line(
            ExternalSourceApp::Claude,
            r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":"toolu_1","name":"Read","input":{"file_path":"/tmp/a.rs"}}]}}"#,
            &mut st,
            &tx,
        )
        .await;
        parse_cli_json_line(
            ExternalSourceApp::Claude,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"fn main() {}","is_error":false}]}}"#,
            &mut st,
            &tx,
        )
        .await;
        drop(tx);
        let mut claude_chunks = Vec::new();
        while let Some(Ok(c)) = rx.recv().await {
            claude_chunks.push(c);
        }
        assert!(claude_chunks.iter().any(|c| matches!(
            c,
            StreamChunk::NativeToolStart { id, name, input, .. }
            if id == "toolu_1" && name == "read" && input["path"] == "/tmp/a.rs"
        )));
        assert!(claude_chunks.iter().any(|c| matches!(
            c,
            StreamChunk::NativeToolFinish { id, name, output, error, .. }
            if id == "toolu_1" && name == "read" && output == "fn main() {}" && error.is_none()
        )));

        // 3. DSH: tool_call + tool_result
        let (tx, mut rx) = mpsc::channel(16);
        let mut st = CliStreamParseState::default();
        parse_cli_json_line(
            ExternalSourceApp::DeepSeekHarness,
            r#"{"type":"tool_call","callId":"call_01","tool":"bash","input":{"command":"echo HI_DSH"}}"#,
            &mut st,
            &tx,
        )
        .await;
        parse_cli_json_line(
            ExternalSourceApp::DeepSeekHarness,
            r#"{"type":"tool_result","callId":"call_01","status":"completed","result":"HI_DSH\n"}"#,
            &mut st,
            &tx,
        )
        .await;
        drop(tx);
        let mut dsh_chunks = Vec::new();
        while let Some(Ok(c)) = rx.recv().await {
            dsh_chunks.push(c);
        }
        assert!(dsh_chunks.iter().any(|c| matches!(
            c,
            StreamChunk::NativeToolFinish { id, name, input, output, .. }
            if id == "call_01" && name == "shell" && input["command"] == "echo HI_DSH" && output == "HI_DSH\n"
        )));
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

    #[test]
    fn preserves_slash_command_prefix_and_dispatches_codex_native_review() {
        let bridge = NativeMcpBridgeConfig {
            mcp_url: "http://127.0.0.1:9999/mcp/tok".to_owned(),
            instructions: Some("Use subagent tools".to_owned()),
            collaboration_mode: Some("subagent".to_owned()),
        };
        assert_eq!(
            format_cli_prompt(
                ExternalSourceApp::Agy,
                "/plan add multiply",
                None,
                Some(&bridge),
                None,
                &[],
            ),
            "/plan add multiply"
        );
        assert!(
            format_cli_prompt(
                ExternalSourceApp::Codex,
                "hello world",
                None,
                Some(&bridge),
                None,
                &[],
            )
            .starts_with("<collaboration_mode>")
        );

        let rev_default = build_cli_invocation(
            ExternalSourceApp::Codex,
            "/review",
            Some("gpt-6.2-sol"),
            Some("low"),
            Some("thread-existing"),
            &NativeCliInvocationOptions::default(),
        );
        assert_eq!(rev_default.args[0], "exec");
        assert_eq!(rev_default.args[1], "review");
        assert!(rev_default.args.contains(&"--uncommitted".to_owned()));
        assert!(rev_default.args.contains(&"--ephemeral".to_owned()));
        assert!(rev_default.preserve_session_id);
        assert!(rev_default.stdin_payload.is_none());

        let rev_sha = build_cli_invocation(
            ExternalSourceApp::Codex,
            "/review a19e259",
            None,
            None,
            None,
            &NativeCliInvocationOptions::default(),
        );
        assert!(rev_sha.args.contains(&"--commit".to_owned()));
        assert!(rev_sha.args.contains(&"a19e259".to_owned()));
        assert!(!rev_sha.preserve_session_id);

        let rev_custom = build_cli_invocation(
            ExternalSourceApp::Codex,
            "/review focus on auth checks",
            None,
            None,
            None,
            &NativeCliInvocationOptions::default(),
        );
        assert!(rev_custom.args.contains(&"-".to_owned()));
        assert_eq!(
            rev_custom.stdin_payload.as_deref(),
            Some("focus on auth checks")
        );
    }

    #[test]
    fn includes_prior_history_when_native_session_id_is_missing() -> std::io::Result<()> {
        let home = tempfile::tempdir()?;
        let req = ChatRequest {
            model: pigu_schema::provider::ModelRef {
                id: "agy/gemini-4-neon".to_owned(),
                provider_id: "local".to_owned(),
                variant: None,
            },
            system: Vec::new(),
            messages: vec![
                ChatMessage::User(vec![UserContentPart::Text("Remember token ABC".to_owned())]),
                ChatMessage::Assistant(vec![crate::types::AssistantMessageBlock::Text(
                    "OK ABC".to_owned(),
                )]),
                ChatMessage::User(vec![UserContentPart::Text("Summarize so far".to_owned())]),
            ],
            tools: Vec::new(),
            max_tokens: None,
            temperature: None,
            response_format: None,
            cwd: PathBuf::from("/tmp"),
            session_id: "ses_handoff_1".to_owned(),
            native_session_id: None,
            mcp_bridge: None,
            native_context: None,
        };
        let (prompt, handoff_path) = build_cli_prompt_with_handoff(&req, Some(home.path()));
        assert!(
            handoff_path.is_some(),
            "JSONL handoff file must be written on disk"
        );
        if let Some(handoff_file) = handoff_path {
            assert!(handoff_file.is_file());
            let jsonl = std::fs::read_to_string(&handoff_file)?;
            assert!(jsonl.contains(r#""role":"user""#) && jsonl.contains("Remember token ABC"));
            assert!(jsonl.contains(r#""role":"assistant""#) && jsonl.contains("OK ABC"));
            assert!(prompt.contains(&handoff_file.display().to_string()));
        }
        assert!(prompt.contains("<conversation_context>"));
        assert!(prompt.contains("Remember token ABC"));
        assert!(prompt.contains("OK ABC"));
        assert!(prompt.ends_with("Summarize so far"));

        // Verify test wrapper still produces a valid prompt.
        let prompt_default = build_cli_prompt_from_request(&req);
        assert!(prompt_default.contains("<conversation_context>"));
        Ok(())
    }

    #[tokio::test]
    async fn ignores_claude_subagent_assistant_messages_and_captures_codex_top_level_error() {
        let (tx, mut rx) = mpsc::channel(16);
        let mut state = CliStreamParseState::default();
        parse_cli_json_line(
            ExternalSourceApp::Claude,
            r#"{"type":"assistant","parent_tool_use_id":"toolu_parent","message":{"id":"msg_sub","content":[{"type":"text","text":"subagent leak"},{"type":"tool_use","id":"toolu_sub","name":"Bash","input":{"command":"ls"}}]}}"#,
            &mut state,
            &tx,
        )
        .await;
        drop(tx);
        assert!(
            rx.recv().await.is_none(),
            "Claude subagent assistant frames must not leak text or tool cards into parent turn"
        );

        let (tx2, _rx2) = mpsc::channel(16);
        let mut codex_state = CliStreamParseState::default();
        parse_cli_json_line(
            ExternalSourceApp::Codex,
            r#"{"type":"error","message":"rate limit exceeded"}"#,
            &mut codex_state,
            &tx2,
        )
        .await;
        assert!(codex_state.had_error);
        assert_eq!(
            codex_state.error_message.as_deref(),
            Some("rate limit exceeded")
        );
    }

    #[test]
    fn prefers_untruncated_agy_transcript_full_jsonl() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let logs = dir
            .path()
            .join(".gemini/antigravity-cli/brain/conv-1/.system_generated/logs");
        std::fs::create_dir_all(&logs)?;
        std::fs::write(logs.join("transcript.jsonl"), "{}\n")?;
        std::fs::write(logs.join("transcript_full.jsonl"), "{}\n")?;
        let found = find_agy_transcript_path(dir.path(), "conv-1");
        assert!(
            found
                .as_deref()
                .is_some_and(|p| p.ends_with("transcript_full.jsonl"))
        );
        Ok(())
    }

    #[tokio::test]
    async fn captures_opencode_uppercase_session_id_key() {
        let (tx, mut rx) = mpsc::channel(16);
        let mut state = CliStreamParseState::default();
        parse_cli_json_line(
            ExternalSourceApp::OpenCode,
            r#"{"type":"text","sessionID":"ses_opencode_42","part":{"text":"hello"}}"#,
            &mut state,
            &tx,
        )
        .await;
        drop(tx);

        let mut sid = None;
        let mut text = String::new();
        while let Some(Ok(chunk)) = rx.recv().await {
            match chunk {
                StreamChunk::NativeSessionId(s) => sid = Some(s),
                StreamChunk::TextDelta(t) => text.push_str(&t),
                _ => {}
            }
        }
        assert_eq!(sid.as_deref(), Some("ses_opencode_42"));
        assert_eq!(text, "hello");
    }
}
