//! Pure-Rust SSH client (`russh` + `ring`) for Android and platforms without `/usr/bin/ssh`.
//!
//! Reuses Pigu's exact `ipc = "ssh"` state machine, interactive `SshPrompt` dialog, remote
//! `pigu` discovery/auto-bootstrap shell scripts, and [`LoopbackProxy`] CORS + Basic Auth layer,
//! replacing OpenSSH subprocesses with in-process encrypted SSH exec & `direct-tcpip` forwarding.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use russh::client::{self, KeyboardInteractiveAuthResponse};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate, load_secret_key};
use russh::{ChannelMsg, Disconnect};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::proxy::{ProxyConfig, spawn_loopback_proxy};
use crate::ssh::{
    AttemptTaskCtx, ParsedTarget, RemoteAddress, SshAttemptFailure, SshConfig, SshErrorCode,
    SshHttp, SshLiveConnection, SshPrompt, build_discover_script,
    build_remote_direct_install_script, build_remote_stdin_install_script, clean_release_semver,
    compare_semver, current_target_version, fail_attempt, is_attempt_current, is_paused_for_auth,
    load_or_download_release_archive, mark_ready, parse_connection_address, parse_registration,
    parse_remote_platform, parse_target, pause_for_background_auth, sanitize_failure_detail,
    set_prompt, shell_single_quote, update_destination, wait_until_ready,
};
use crate::storage::DesktopStorage;

const KNOWN_HOSTS_NAMESPACE: &str = "plugin.ssh.known_hosts";
const SSH_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const SSH_EXEC_DISCOVER_TIMEOUT: Duration = Duration::from_secs(60);
const SSH_EXEC_INSTALL_TIMEOUT: Duration = Duration::from_secs(240);
const SSH_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
const SSH_KEEPALIVE_MAX: usize = 3;
const SSH_PROMPT_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_PASSWORD_ATTEMPTS: usize = 3;
const EXEC_STDIN_CHUNK_BYTES: usize = 32 * 1024;

/// Resolved TCP endpoint and credentials extracted from a parsed SSH target string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NativeSshEndpoint {
    /// Remote SSH username.
    pub(crate) user: String,
    /// Remote hostname or IP literal (without surrounding IPv6 brackets).
    pub(crate) host: String,
    /// Remote TCP port (default `22`).
    pub(crate) port: u16,
    /// Explicit identity file paths (`-i` / `-o IdentityFile=...`).
    pub(crate) identity_files: Vec<PathBuf>,
}

impl NativeSshEndpoint {
    /// Formats the canonical destination string (`user@host:port`) shown in the UI.
    #[must_use]
    pub(crate) fn destination(&self) -> String {
        format!("{}@{}:{}", self.user, self.host, self.port)
    }

    /// Stable key used to store/verify the server's TOFU host-key fingerprint.
    #[must_use]
    pub(crate) fn known_host_key(&self) -> String {
        format!("{}:{}", self.host.to_ascii_lowercase(), self.port)
    }

    /// Socket address tuple suitable for `tokio::net::ToSocketAddrs`.
    #[must_use]
    pub(crate) fn socket_addr(&self) -> (&str, u16) {
        (self.host.as_str(), self.port)
    }
}

/// Extracts `user`, `host`, `port`, and identity key paths from a validated [`ParsedTarget`].
pub(crate) fn resolve_native_endpoint(
    target: &ParsedTarget,
) -> Result<NativeSshEndpoint, SshAttemptFailure> {
    let mut user: Option<String> = None;
    let mut host_override: Option<String> = None;
    let mut port: Option<u16> = None;
    let mut identity_files = Vec::new();

    let mut idx = 0;
    while idx < target.args.len() {
        let flag = target.args[idx].as_str();
        let next = target.args.get(idx + 1).map(String::as_str);
        match (flag, next) {
            ("-p", Some(val)) => {
                if let Ok(parsed) = val.parse::<u16>()
                    && parsed > 0
                {
                    port = Some(parsed);
                }
                idx += 2;
            }
            ("-l", Some(val)) => {
                if !val.trim().is_empty() {
                    user = Some(val.trim().to_owned());
                }
                idx += 2;
            }
            ("-i", Some(val)) => {
                identity_files.push(expand_tilde_path(val));
                idx += 2;
            }
            ("-o", Some(opt)) => {
                if let Some((raw_key, raw_val)) = opt
                    .split_once('=')
                    .or_else(|| opt.split_once(|c: char| c.is_ascii_whitespace()))
                {
                    let key = raw_key.trim().to_ascii_lowercase();
                    let val = raw_val.trim();
                    match key.as_str() {
                        "user" if !val.is_empty() => user = Some(val.to_owned()),
                        "hostname" if !val.is_empty() => host_override = Some(val.to_owned()),
                        "port" => {
                            if let Ok(parsed) = val.parse::<u16>()
                                && parsed > 0
                            {
                                port = Some(parsed);
                            }
                        }
                        "identityfile" if !val.is_empty() => {
                            identity_files.push(expand_tilde_path(val));
                        }
                        _ => {}
                    }
                }
                idx += 2;
            }
            ("-F" | "-J", Some(_)) => {
                idx += 2;
            }
            _ => {
                idx += 1;
            }
        }
    }

    let (target_user, raw_host) = match target.host.rsplit_once('@') {
        Some((u, h)) if !u.is_empty() => (Some(u.to_owned()), h),
        _ => (None, target.host.as_str()),
    };

    let (parsed_host, inline_port) = split_host_and_optional_port(raw_host)?;
    let final_host = host_override.unwrap_or(parsed_host);
    if final_host.is_empty() {
        return Err(SshAttemptFailure::new(
            SshErrorCode::Input,
            "SSH target hostname is empty",
        ));
    }

    let final_user = target_user
        .or(user)
        .or_else(|| std::env::var("USER").ok().filter(|v| !v.trim().is_empty()))
        .unwrap_or_else(|| "root".to_owned());
    let final_port = port.or(inline_port).unwrap_or(22);

    Ok(NativeSshEndpoint {
        user: final_user,
        host: final_host,
        port: final_port,
        identity_files,
    })
}

fn split_host_and_optional_port(raw: &str) -> Result<(String, Option<u16>), SshAttemptFailure> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((ipv6, tail)) = rest.split_once(']') else {
            return Err(SshAttemptFailure::new(
                SshErrorCode::Input,
                "invalid bracketed IPv6 SSH host",
            ));
        };
        if let Some(port_str) = tail.strip_prefix(':') {
            let parsed = port_str
                .parse::<u16>()
                .ok()
                .filter(|&p| p > 0)
                .ok_or_else(|| SshAttemptFailure::new(SshErrorCode::Input, "invalid SSH port"))?;
            return Ok((ipv6.to_owned(), Some(parsed)));
        }
        if tail.is_empty() {
            return Ok((ipv6.to_owned(), None));
        }
        return Err(SshAttemptFailure::new(
            SshErrorCode::Input,
            "invalid SSH host suffix",
        ));
    }

    // Only treat `host:port` as an inline port when there is exactly one colon (not raw IPv6).
    if trimmed.matches(':').count() == 1
        && let Some((host, port_str)) = trimmed.split_once(':')
        && !host.is_empty()
        && let Ok(parsed) = port_str.parse::<u16>()
        && parsed > 0
    {
        return Ok((host.to_owned(), Some(parsed)));
    }

    Ok((trimmed.to_owned(), None))
}

fn expand_tilde_path(raw: &str) -> PathBuf {
    if let Some(stripped) = raw.strip_prefix("~/")
        && let Some(home) = crate::resolve_user_home_dir()
    {
        return home.join(stripped);
    }
    PathBuf::from(raw)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HostKeyDecision {
    Matched,
    Unknown,
    Mismatch { expected: String },
}

fn check_known_host_fingerprint(
    storage: &DesktopStorage,
    host_key: &str,
    actual_fingerprint: &str,
) -> HostKeyDecision {
    let saved = storage
        .items(KNOWN_HOSTS_NAMESPACE)
        .ok()
        .and_then(|snap| snap.items.get(host_key).cloned());
    match saved {
        Some(expected) if expected == actual_fingerprint => HostKeyDecision::Matched,
        Some(expected) => HostKeyDecision::Mismatch { expected },
        None => HostKeyDecision::Unknown,
    }
}

fn save_known_host_fingerprint(storage: &DesktopStorage, host_key: &str, fingerprint: &str) {
    let mut insert = HashMap::new();
    insert.insert(host_key.to_owned(), fingerprint.to_owned());
    let _ = storage.update(KNOWN_HOSTS_NAMESPACE, &insert, &[]);
}

fn is_affirmative_confirmation(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "y" | "yes" | "true" | "1" | "ok"
    )
}

#[derive(Debug, Default)]
struct HostKeyStatus {
    mismatch_detail: Option<String>,
    user_rejected: bool,
}

struct NativeSshHandler {
    ctx: AttemptTaskCtx,
    server_id: String,
    attempt: u64,
    host_key_id: String,
    host_key_status: Arc<Mutex<HostKeyStatus>>,
}

impl client::Handler for NativeSshHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let public_key = server_public_key.public_key();
        let fingerprint = public_key.fingerprint(HashAlg::Sha256).to_string();
        let algo = public_key.algorithm().as_str().to_owned();

        match check_known_host_fingerprint(&self.ctx.storage, &self.host_key_id, &fingerprint) {
            HostKeyDecision::Matched => Ok(true),
            HostKeyDecision::Mismatch { expected } => {
                if let Ok(mut guard) = self.host_key_status.lock() {
                    guard.mismatch_detail = Some(format!(
                        "Remote host identification has changed for {} (expected {expected}, got {fingerprint})",
                        self.host_key_id
                    ));
                }
                Ok(false)
            }
            HostKeyDecision::Unknown => {
                let prompt_text = format!(
                    "The authenticity of host '{}' can't be established.\n{} key fingerprint is {}.\nAre you sure you want to continue connecting?",
                    self.host_key_id, algo, fingerprint
                );
                let answer =
                    prompt_user(&self.ctx, &self.server_id, self.attempt, prompt_text, true).await;
                if answer.as_deref().is_some_and(is_affirmative_confirmation) {
                    save_known_host_fingerprint(&self.ctx.storage, &self.host_key_id, &fingerprint);
                    Ok(true)
                } else {
                    if let Ok(mut guard) = self.host_key_status.lock() {
                        guard.user_rejected = true;
                    }
                    Ok(false)
                }
            }
        }
    }
}

/// Prompts the user through Pigu's unified `SshPrompt` UI flow and awaits their response.
///
/// Mirrors `handle_askpass_connection` in `ssh.rs`: if the attempt is non-interactive (background
/// reconnect), cleanly pauses the server into `SshStage::Authentication` and returns `None`.
async fn prompt_user(
    ctx: &AttemptTaskCtx,
    id: &str,
    attempt: u64,
    text: String,
    confirm: bool,
) -> Option<String> {
    if !pause_for_background_auth(ctx, id, attempt) {
        return None;
    }

    let prompt_id = Uuid::new_v4().to_string();
    let (resp_tx, resp_rx) = oneshot::channel::<String>();

    if let Ok(mut map) = ctx.responders.lock() {
        map.insert(prompt_id.clone(), resp_tx);
    }

    let prompt_obj = SshPrompt {
        id: prompt_id.clone(),
        text,
        confirm,
    };
    set_prompt(&ctx.app, &ctx.inner, id, attempt, Some(prompt_obj));

    let answer = tokio::time::timeout(SSH_PROMPT_TIMEOUT, resp_rx)
        .await
        .ok()
        .and_then(Result::ok);

    if let Ok(mut map) = ctx.responders.lock() {
        map.remove(&prompt_id);
    }
    set_prompt(&ctx.app, &ctx.inner, id, attempt, None);

    answer
}

struct ExecOutput {
    exit_code: Option<u32>,
    stdout: String,
    stderr: String,
}

async fn exec_remote(
    handle: &client::Handle<NativeSshHandler>,
    command: &str,
    stdin_payload: Option<&[u8]>,
    timeout: Duration,
) -> Result<ExecOutput, String> {
    tokio::time::timeout(timeout, async {
        let mut channel = handle
            .channel_open_session()
            .await
            .map_err(|e| format!("failed opening SSH exec channel: {e}"))?;
        channel
            .exec(true, command)
            .await
            .map_err(|e| format!("failed starting remote command over SSH: {e}"))?;

        if let Some(payload) = stdin_payload {
            for chunk in payload.chunks(EXEC_STDIN_CHUNK_BYTES) {
                channel
                    .data(chunk)
                    .await
                    .map_err(|e| format!("failed writing stdin over SSH: {e}"))?;
            }
            channel
                .eof()
                .await
                .map_err(|e| format!("failed sending SSH EOF: {e}"))?;
        }

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut exit_code = None;

        while let Some(msg) = channel.wait().await {
            match msg {
                ChannelMsg::Data { data } => stdout.extend_from_slice(data.as_ref()),
                ChannelMsg::ExtendedData { data, ext } => {
                    if ext == 1 {
                        stderr.extend_from_slice(data.as_ref());
                    }
                }
                ChannelMsg::ExitStatus { exit_status } => {
                    exit_code = Some(exit_status);
                }
                ChannelMsg::Close => break,
                _ => {}
            }
        }

        Ok(ExecOutput {
            exit_code,
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        })
    })
    .await
    .map_err(|_| "Timed out executing remote command over SSH".to_owned())?
}

enum NativeDiscoverOutcome {
    Ready(RemoteAddress),
    NeedsInstallOrUpgrade {
        platform: String,
        target_version: String,
    },
}

async fn discover_remote_native(
    handle: &client::Handle<NativeSshHandler>,
    replace: bool,
    target_version: Option<&str>,
) -> Result<NativeDiscoverOutcome, SshAttemptFailure> {
    let script = build_discover_script(replace, target_version);
    let out = exec_remote(
        handle,
        "sh -s",
        Some(script.as_bytes()),
        SSH_EXEC_DISCOVER_TIMEOUT,
    )
    .await
    .map_err(|detail| SshAttemptFailure::new(SshErrorCode::Connection, detail))?;

    if out.exit_code != Some(0) {
        let code_i32 = out.exit_code.and_then(|c| i32::try_from(c).ok());
        let detail = sanitize_failure_detail(code_i32, &out.stdout, &out.stderr);
        return Err(SshAttemptFailure::new(SshErrorCode::Connection, detail));
    }

    let cli_missing = out
        .stdout
        .lines()
        .any(|line| line.trim() == "OPENCODE_SSH_CLI_MISSING=1");
    let version_outdated = out
        .stdout
        .lines()
        .any(|line| line.trim() == "OPENCODE_SSH_VERSION_OUTDATED=1");
    if cli_missing || version_outdated {
        let platform = parse_remote_platform(&out.stdout);
        let install_ver = target_version
            .and_then(clean_release_semver)
            .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned());
        return Ok(NativeDiscoverOutcome::NeedsInstallOrUpgrade {
            platform,
            target_version: install_ver,
        });
    }

    let reg = parse_registration(&out.stdout).ok_or_else(|| {
        SshAttemptFailure::new(
            SshErrorCode::Service,
            "Remote Pigu service did not report an active registration",
        )
    })?;
    Ok(NativeDiscoverOutcome::Ready(parse_connection_address(
        &reg,
    )?))
}

async fn discover_or_upgrade_native(
    handle: &client::Handle<NativeSshHandler>,
    host_label: &str,
    replace: bool,
    target_version: Option<&str>,
) -> Result<RemoteAddress, SshAttemptFailure> {
    match discover_remote_native(handle, replace, target_version).await? {
        NativeDiscoverOutcome::Ready(addr) => Ok(addr),
        NativeDiscoverOutcome::NeedsInstallOrUpgrade {
            platform,
            target_version: install_ver,
        } => {
            info!(
                host = %host_label,
                platform = %platform,
                version = %install_ver,
                "installing/upgrading remote Pigu CLI over pure-Rust SSH"
            );
            install_remote_cli_native(handle, host_label, &platform, &install_ver).await?;
            match discover_remote_native(handle, true, None).await? {
                NativeDiscoverOutcome::Ready(addr) => {
                    if let Some(got) = clean_release_semver(&addr.version)
                        && compare_semver(&got, &install_ver).is_lt()
                    {
                        return Err(SshAttemptFailure::new(
                            SshErrorCode::Version,
                            format!(
                                "Remote Pigu service restarted as v{got}, expected v{install_ver}"
                            ),
                        ));
                    }
                    Ok(addr)
                }
                NativeDiscoverOutcome::NeedsInstallOrUpgrade { .. } => Err(SshAttemptFailure::new(
                    SshErrorCode::Install,
                    "Remote Pigu CLI still unavailable after upgrade",
                )),
            }
        }
    }
}

async fn install_remote_cli_native(
    handle: &client::Handle<NativeSshHandler>,
    host_label: &str,
    platform: &str,
    version: &str,
) -> Result<(), SshAttemptFailure> {
    let clean_ver = clean_release_semver(version).ok_or_else(|| {
        SshAttemptFailure::new(
            SshErrorCode::Version,
            format!("invalid target release version `{version}`"),
        )
    })?;
    let release_url = format!(
        "https://github.com/AntarcticLu/pigu/releases/download/v{clean_ver}/pigu-{platform}.tar.gz"
    );

    // Path A: Try direct remote download on the SSH server.
    let direct_script = build_remote_direct_install_script(&release_url);
    if let Ok(out) = exec_remote(
        handle,
        "sh -s",
        Some(direct_script.as_bytes()),
        SSH_EXEC_INSTALL_TIMEOUT,
    )
    .await
        && out.exit_code == Some(0)
    {
        return Ok(());
    }

    // Path B: Download locally and stream archive over SSH stdin into remote `sh -c`.
    info!(
        host = %host_label,
        platform = %platform,
        version = %clean_ver,
        "direct remote download failed; streaming release archive over pure-Rust SSH stdin"
    );
    let archive_bytes = load_or_download_release_archive(platform, &clean_ver, &release_url)
        .await
        .map_err(|detail| SshAttemptFailure::new(SshErrorCode::Install, detail))?;

    let stdin_script = build_remote_stdin_install_script();
    let cmd = format!("sh -c {}", shell_single_quote(&stdin_script));
    let out = exec_remote(handle, &cmd, Some(&archive_bytes), SSH_EXEC_INSTALL_TIMEOUT)
        .await
        .map_err(|detail| SshAttemptFailure::new(SshErrorCode::Install, detail))?;

    if out.exit_code != Some(0) {
        let code_i32 = out.exit_code.and_then(|c| i32::try_from(c).ok());
        let detail = sanitize_failure_detail(code_i32, &out.stdout, &out.stderr);
        return Err(SshAttemptFailure::new(SshErrorCode::Install, detail));
    }

    Ok(())
}

async fn authenticate_native(
    handle: &mut client::Handle<NativeSshHandler>,
    ctx: &AttemptTaskCtx,
    id: &str,
    attempt: u64,
    endpoint: &NativeSshEndpoint,
) -> Result<(), SshAttemptFailure> {
    // 1. Try `none` authentication first (rare, zero-cost).
    if let Ok(res) = handle.authenticate_none(&endpoint.user).await
        && res.success()
    {
        return Ok(());
    }

    // 2. Try explicit `-i` keys and standard keys stored under `<home>/.ssh/`.
    let mut key_candidates = endpoint.identity_files.clone();
    if let Some(home) = crate::resolve_user_home_dir() {
        let ssh_dir = home.join(".ssh");
        for name in ["id_ed25519", "id_ecdsa", "id_rsa"] {
            let candidate = ssh_dir.join(name);
            if candidate.is_file() && !key_candidates.contains(&candidate) {
                key_candidates.push(candidate);
            }
        }
    }

    let rsa_hash = handle
        .best_supported_rsa_hash()
        .await
        .ok()
        .flatten()
        .flatten();
    for key_path in key_candidates {
        if !key_path.is_file() {
            continue;
        }
        let loaded = if let Ok(key) = load_secret_key(&key_path, None) {
            Some(key)
        } else {
            // Retry once with an interactive passphrase prompt if the key is encrypted.
            let label = key_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("private key");
            let prompt_text = format!("Enter passphrase for key '{label}':");
            match prompt_user(ctx, id, attempt, prompt_text, false).await {
                Some(passphrase) if !passphrase.is_empty() => {
                    load_secret_key(&key_path, Some(&passphrase)).ok()
                }
                _ => None,
            }
        };

        if let Some(private_key) = loaded {
            let key_with_alg = PrivateKeyWithHashAlg::new(Arc::new(private_key), rsa_hash);
            match handle
                .authenticate_publickey(&endpoint.user, key_with_alg)
                .await
            {
                Ok(res) if res.success() => return Ok(()),
                Ok(_) => debug!(key = %key_path.display(), "SSH public key rejected by server"),
                Err(err) => {
                    warn!(key = %key_path.display(), error = %err, "SSH public key auth error");
                }
            }
        }
    }

    // 3. Interactive password / keyboard-interactive authentication via Pigu's `SshPrompt` UI.
    for attempt_idx in 0..MAX_PASSWORD_ATTEMPTS {
        let prompt_text = if attempt_idx == 0 {
            format!("{}@{}'s password:", endpoint.user, endpoint.host)
        } else {
            format!(
                "Permission denied, please try again.\n{}@{}'s password:",
                endpoint.user, endpoint.host
            )
        };

        let Some(password) = prompt_user(ctx, id, attempt, prompt_text, false).await else {
            return Err(SshAttemptFailure::new(
                SshErrorCode::Connection,
                "SSH authentication cancelled",
            ));
        };

        match handle
            .authenticate_password(&endpoint.user, &password)
            .await
        {
            Ok(res) if res.success() => return Ok(()),
            Ok(_) => {}
            Err(err) => {
                debug!(error = %err, "SSH password auth returned error; trying keyboard-interactive");
            }
        }

        // Many Linux/PAM servers require `keyboard-interactive` instead of raw `password`.
        if try_keyboard_interactive(handle, ctx, id, attempt, &endpoint.user, &password).await {
            return Ok(());
        }
    }

    Err(SshAttemptFailure::new(
        SshErrorCode::Connection,
        format!("Permission denied for {}@{}", endpoint.user, endpoint.host),
    ))
}

async fn try_keyboard_interactive(
    handle: &mut client::Handle<NativeSshHandler>,
    ctx: &AttemptTaskCtx,
    id: &str,
    attempt: u64,
    user: &str,
    initial_password: &str,
) -> bool {
    let Ok(mut resp) = handle
        .authenticate_keyboard_interactive_start(user, None)
        .await
    else {
        return false;
    };

    let mut used_initial = false;
    for _ in 0..6 {
        match resp {
            KeyboardInteractiveAuthResponse::Success => return true,
            KeyboardInteractiveAuthResponse::Failure { .. } => return false,
            KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                let mut answers = Vec::with_capacity(prompts.len());
                for p in prompts {
                    if !used_initial && !p.echo {
                        used_initial = true;
                        answers.push(initial_password.to_owned());
                    } else {
                        let text = if p.prompt.trim().is_empty() {
                            "SSH verification code:".to_owned()
                        } else {
                            p.prompt
                        };
                        match prompt_user(ctx, id, attempt, text, false).await {
                            Some(val) => answers.push(val),
                            None => return false,
                        }
                    }
                }
                match handle
                    .authenticate_keyboard_interactive_respond(answers)
                    .await
                {
                    Ok(next) => resp = next,
                    Err(_) => return false,
                }
            }
        }
    }
    false
}

struct DirectTcpForwarder {
    local_port: u16,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl DirectTcpForwarder {
    fn stop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for DirectTcpForwarder {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn spawn_direct_tcpip_forwarder(
    handle: Arc<client::Handle<NativeSshHandler>>,
    remote_host: String,
    remote_port: u16,
) -> Result<DirectTcpForwarder, SshAttemptFailure> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|err| {
        SshAttemptFailure::new(
            SshErrorCode::Connection,
            format!("failed binding local SSH forward listener: {err}"),
        )
    })?;
    let local_port = listener
        .local_addr()
        .map_err(|err| SshAttemptFailure::new(SshErrorCode::Connection, err.to_string()))?
        .port();

    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    let target_host = remote_host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();

    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                biased;
                _ = &mut shutdown_rx => break,
                res = listener.accept() => match res {
                    Ok(pair) => pair,
                    Err(_) => break,
                },
            };
            let (mut local_stream, peer_addr) = accepted;
            let _ = local_stream.set_nodelay(true);
            let ssh_handle = Arc::clone(&handle);
            let dst_host = target_host.clone();
            tokio::spawn(async move {
                let channel = match ssh_handle
                    .channel_open_direct_tcpip(
                        dst_host,
                        u32::from(remote_port),
                        "127.0.0.1",
                        u32::from(peer_addr.port()),
                    )
                    .await
                {
                    Ok(ch) => ch,
                    Err(err) => {
                        debug!(error = %err, "direct-tcpip channel open failed");
                        return;
                    }
                };
                let mut ssh_stream = channel.into_stream();
                let _ = tokio::io::copy_bidirectional(&mut local_stream, &mut ssh_stream).await;
                let _ = ssh_stream.shutdown().await;
            });
        }
    });

    Ok(DirectTcpForwarder {
        local_port,
        shutdown_tx: Some(shutdown_tx),
    })
}

/// Runs the full pure-Rust SSH connect -> auth -> discover -> `direct-tcpip` forward -> proxy
/// lifecycle for one attempt (used on Android and optionally on desktop via `PIGU_SSH_NATIVE=1`).
pub(crate) async fn run_native_attempt(
    ctx: AttemptTaskCtx,
    config: SshConfig,
    attempt: u64,
    replace: bool,
    mut cancel_rx: oneshot::Receiver<()>,
) {
    let total_start = Instant::now();
    let id = config.id.clone();

    let target = match parse_target(&config.target) {
        Ok(parsed) => parsed,
        Err(failure) => {
            fail_attempt(
                &ctx.app,
                &ctx.storage,
                &ctx.inner,
                &ctx.notify,
                &id,
                attempt,
                failure,
            );
            return;
        }
    };

    let endpoint = match resolve_native_endpoint(&target) {
        Ok(ep) => ep,
        Err(failure) => {
            fail_attempt(
                &ctx.app,
                &ctx.storage,
                &ctx.inner,
                &ctx.notify,
                &id,
                attempt,
                failure,
            );
            return;
        }
    };

    update_destination(&ctx.app, &ctx.inner, &id, attempt, endpoint.destination());

    if cancel_rx.try_recv().is_ok() || !is_attempt_current(&ctx.inner, &id, attempt) {
        return;
    }

    let mut raw_config = client::Config::default();
    raw_config.inactivity_timeout = None;
    raw_config.keepalive_interval = Some(SSH_KEEPALIVE_INTERVAL);
    raw_config.keepalive_max = SSH_KEEPALIVE_MAX;
    let ssh_config = Arc::new(raw_config);
    let host_key_status = Arc::new(Mutex::new(HostKeyStatus::default()));
    let handler = NativeSshHandler {
        ctx: ctx.clone(),
        server_id: id.clone(),
        attempt,
        host_key_id: endpoint.known_host_key(),
        host_key_status: Arc::clone(&host_key_status),
    };

    let connect_fut = tokio::time::timeout(
        SSH_CONNECT_TIMEOUT,
        client::connect(ssh_config, endpoint.socket_addr(), handler),
    );
    let mut handle = tokio::select! {
        biased;
        _ = &mut cancel_rx => return,
        res = connect_fut => match res {
            Ok(Ok(session)) => session,
            Ok(Err(err)) => {
                if is_paused_for_auth(&ctx.inner, &id, attempt) {
                    return;
                }
                let failure = classify_connect_error(&host_key_status, &err);
                fail_attempt(&ctx.app, &ctx.storage, &ctx.inner, &ctx.notify, &id, attempt, failure);
                return;
            }
            Err(_) => {
                fail_attempt(
                    &ctx.app,
                    &ctx.storage,
                    &ctx.inner,
                    &ctx.notify,
                    &id,
                    attempt,
                    SshAttemptFailure::new(
                        SshErrorCode::Connection,
                        format!("Timed out connecting to {}:{}", endpoint.host, endpoint.port),
                    ),
                );
                return;
            }
        }
    };

    // Authenticate (none -> private keys -> password / keyboard-interactive).
    let auth_outcome = tokio::select! {
        biased;
        _ = &mut cancel_rx => {
            let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
            return;
        }
        res = authenticate_native(&mut handle, &ctx, &id, attempt, &endpoint) => res,
    };
    if let Err(failure) = auth_outcome {
        let auth_paused = is_paused_for_auth(&ctx.inner, &id, attempt);
        let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
        if !auth_paused {
            fail_attempt(
                &ctx.app,
                &ctx.storage,
                &ctx.inner,
                &ctx.notify,
                &id,
                attempt,
                failure,
            );
        }
        return;
    }

    let target_version = current_target_version(&ctx.inner, &id);

    // Discover or zero-preinstall upgrade the remote Pigu backend over the live SSH session.
    let discover_start = Instant::now();
    let remote = tokio::select! {
        biased;
        _ = &mut cancel_rx => {
            let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
            return;
        }
        res = discover_or_upgrade_native(&handle, &endpoint.host, replace, target_version.as_deref()) => match res {
            Ok(addr) => addr,
            Err(failure) => {
                let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
                fail_attempt(&ctx.app, &ctx.storage, &ctx.inner, &ctx.notify, &id, attempt, failure);
                return;
            }
        }
    };
    let discover_ms = discover_start.elapsed().as_millis();

    let shared_handle = Arc::new(handle);
    let mut forwarder = match spawn_direct_tcpip_forwarder(
        Arc::clone(&shared_handle),
        remote.host.clone(),
        remote.port,
    )
    .await
    {
        Ok(fwd) => fwd,
        Err(failure) => {
            let _ = shared_handle
                .disconnect(Disconnect::ByApplication, "", "en")
                .await;
            fail_attempt(
                &ctx.app,
                &ctx.storage,
                &ctx.inner,
                &ctx.notify,
                &id,
                attempt,
                failure,
            );
            return;
        }
    };

    let basic_auth = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("opencode:{}", remote.password))
    );
    let mut proxy = match spawn_loopback_proxy(ProxyConfig {
        upstream_origin: format!("http://127.0.0.1:{}", forwarder.local_port),
        authorization: Some(basic_auth),
        isolate_cookies: false,
        html_patcher: None,
        enable_cors: true,
        preserve_host: false,
        preferred_port: None,
    })
    .await
    {
        Ok(p) => p,
        Err(err) => {
            forwarder.stop();
            let _ = shared_handle
                .disconnect(Disconnect::ByApplication, "", "en")
                .await;
            fail_attempt(
                &ctx.app,
                &ctx.storage,
                &ctx.inner,
                &ctx.notify,
                &id,
                attempt,
                SshAttemptFailure::new(SshErrorCode::Connection, err.to_string()),
            );
            return;
        }
    };

    let http = SshHttp {
        url: proxy.origin.clone(),
        password: remote.password.clone(),
    };

    let ready = tokio::select! {
        biased;
        _ = &mut cancel_rx => {
            proxy.stop();
            forwarder.stop();
            let _ = shared_handle.disconnect(Disconnect::ByApplication, "", "en").await;
            return;
        }
        ok = wait_until_ready(forwarder.local_port, &http, &ctx.inner, &id, attempt) => ok,
    };

    if !ready {
        proxy.stop();
        forwarder.stop();
        let _ = shared_handle
            .disconnect(Disconnect::ByApplication, "", "en")
            .await;
        fail_attempt(
            &ctx.app,
            &ctx.storage,
            &ctx.inner,
            &ctx.notify,
            &id,
            attempt,
            SshAttemptFailure::new(
                SshErrorCode::Service,
                "Timed out waiting for remote Pigu service via pure-Rust SSH tunnel",
            ),
        );
        return;
    }

    let total_ms = total_start.elapsed().as_millis();
    info!(
        id = %id,
        name = %config.name,
        destination = %endpoint.destination(),
        remote_version = %remote.version,
        proxy_url = %http.url,
        forward_port = forwarder.local_port,
        discover_ms,
        total_ms,
        "pure-Rust SSH server ready"
    );

    let live_conn = SshLiveConnection {
        id: id.clone(),
        name: config.name.clone(),
        target: config.target.clone(),
        host: endpoint.host.clone(),
        ssh_args: target.args,
        control_path: None,
    };

    mark_ready(
        &ctx.app,
        &ctx.storage,
        &ctx.inner,
        &ctx.notify,
        &id,
        attempt,
        http,
        live_conn,
    );

    // Stay alive monitoring the SSH session until cancelled or the session closes.
    let dropped = tokio::select! {
        biased;
        _ = &mut cancel_rx => false,
        () = wait_until_session_closed(&shared_handle) => true,
    };

    proxy.stop();
    forwarder.stop();
    let _ = shared_handle
        .disconnect(Disconnect::ByApplication, "", "en")
        .await;

    if dropped && is_attempt_current(&ctx.inner, &id, attempt) {
        warn!(id = %id, "pure-Rust SSH session closed; triggering reconnect");
        fail_attempt(
            &ctx.app,
            &ctx.storage,
            &ctx.inner,
            &ctx.notify,
            &id,
            attempt,
            SshAttemptFailure::new(SshErrorCode::Connection, "SSH connection closed"),
        );
    }
}

async fn wait_until_session_closed(handle: &client::Handle<NativeSshHandler>) {
    let mut interval = tokio::time::interval(Duration::from_secs(2));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        if handle.is_closed() {
            return;
        }
    }
}

fn classify_connect_error(
    host_key_status: &Arc<Mutex<HostKeyStatus>>,
    err: &russh::Error,
) -> SshAttemptFailure {
    if let Ok(guard) = host_key_status.lock() {
        if let Some(detail) = &guard.mismatch_detail {
            return SshAttemptFailure::new(SshErrorCode::HostKey, detail.clone());
        }
        if guard.user_rejected {
            return SshAttemptFailure::new(
                SshErrorCode::HostKey,
                "Host key verification failed (rejected by user)",
            );
        }
    }
    SshAttemptFailure::new(
        SshErrorCode::Connection,
        format!("SSH connect failed: {err}"),
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn resolves_native_endpoint_from_flags_and_user_host() {
        let parsed =
            parse_target("ssh -p 2222 -i ~/.ssh/custom_ed25519 alice@10.20.30.40").unwrap();
        let ep = resolve_native_endpoint(&parsed).unwrap();
        assert_eq!(ep.user, "alice");
        assert_eq!(ep.host, "10.20.30.40");
        assert_eq!(ep.port, 2222);
        assert_eq!(ep.destination(), "alice@10.20.30.40:2222");
        assert_eq!(ep.known_host_key(), "10.20.30.40:2222");
        assert_eq!(ep.identity_files.len(), 1);
    }

    #[test]
    fn resolves_native_endpoint_options_and_ipv6_port() {
        let parsed =
            parse_target("ssh -l ops -o HostName=dev.internal -o Port=2200 alias-box").unwrap();
        let ep = resolve_native_endpoint(&parsed).unwrap();
        assert_eq!(ep.user, "ops");
        assert_eq!(ep.host, "dev.internal");
        assert_eq!(ep.port, 2200);

        let ipv6 = parse_target("root@[::1]:2222").unwrap();
        let ep6 = resolve_native_endpoint(&ipv6).unwrap();
        assert_eq!(ep6.user, "root");
        assert_eq!(ep6.host, "::1");
        assert_eq!(ep6.port, 2222);
    }

    #[test]
    fn known_hosts_tofu_persists_and_detects_key_mismatch() {
        let storage = DesktopStorage::open_in_memory().unwrap();
        let key = "example.com:22";
        assert_eq!(
            check_known_host_fingerprint(&storage, key, "SHA256:aaa"),
            HostKeyDecision::Unknown
        );

        save_known_host_fingerprint(&storage, key, "SHA256:aaa");
        assert_eq!(
            check_known_host_fingerprint(&storage, key, "SHA256:aaa"),
            HostKeyDecision::Matched
        );
        assert_eq!(
            check_known_host_fingerprint(&storage, key, "SHA256:bbb"),
            HostKeyDecision::Mismatch {
                expected: "SHA256:aaa".to_owned(),
            }
        );
    }

    #[test]
    fn parses_affirmative_host_key_confirmations() {
        assert!(is_affirmative_confirmation("yes"));
        assert!(is_affirmative_confirmation("Y"));
        assert!(is_affirmative_confirmation(" true "));
        assert!(!is_affirmative_confirmation("no"));
        assert!(!is_affirmative_confirmation(""));
    }
}
