//! Native Rust SSH main-process GUI plugin host (`ipc = "ssh"`).
//!
//! Mirrors `packages/gui-plugins/src/ssh/{contract,command,bootstrap,controller,askpass}.ts`
//! natively in Rust:
//! - Loads saved SSH servers from [`DesktopStorage`] (`plugin.ssh` / `servers`), with one-time
//!   non-destructive read-only import from Electron Pigu's legacy `drafts.sqlite` when empty.
//! - Uses `OpenSSH` `ControlMaster` multiplexing on Unix so remote service discovery and the
//!   local `-L` TCP forward share one authenticated SSH connection.
//! - Wraps each SSH tunnel behind an in-process [`LoopbackProxy`] with CORS and Basic Auth
//!   injection so `WKWebView` HTTP, SSE, WebSocket, and cross-device SubAgent/Team calls work
//!   without CORS preflight issues.
//! - Implements native `SSH_ASKPASS` support directly via the Pigu executable (zero Node/Bun
//!   runtime dependency).

use std::collections::{HashMap, HashSet};
#[cfg(not(target_os = "android"))]
use std::io::{BufRead, BufReader, Write};
#[cfg(not(target_os = "android"))]
use std::net::{TcpListener as StdTcpListener, TcpStream};
use std::path::PathBuf;
#[cfg(not(target_os = "android"))]
use std::process::{ExitCode, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter};
#[cfg(not(target_os = "android"))]
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader as TokioBufReader};
#[cfg(not(target_os = "android"))]
use tokio::net::TcpListener;
#[cfg(not(target_os = "android"))]
use tokio::process::{Child, Command};
use tokio::sync::{Notify, oneshot};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use url::Url;
#[cfg(not(target_os = "android"))]
use uuid::Uuid;

use crate::error::{DesktopError, DesktopResult};
#[cfg(not(target_os = "android"))]
use crate::proxy::{ProxyConfig, spawn_loopback_proxy};
use crate::storage::DesktopStorage;

const STORAGE_NAMESPACE: &str = "plugin.ssh";
const STORAGE_KEY_SERVERS: &str = "servers";
#[cfg(not(target_os = "android"))]
const ASKPASS_MODE_ENV: &str = "PIGU_SSH_ASKPASS_MODE";
#[cfg(not(target_os = "android"))]
const ASKPASS_PORT_ENV: &str = "OPENCODE_SSH_ASKPASS_PORT";
#[cfg(not(target_os = "android"))]
const ASKPASS_TOKEN_ENV: &str = "OPENCODE_SSH_ASKPASS_TOKEN";
const SSH_RETRY_LIMIT: u32 = 5;
const SSH_RETRY_DELAY: Duration = Duration::from_secs(3);
const HEALTH_POLL_INTERVAL: Duration = Duration::from_millis(50);
const HEALTH_WAIT_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(not(target_os = "android"))]
const DISCOVER_TIMEOUT: Duration = Duration::from_secs(60);
#[cfg(not(target_os = "android"))]
const REMOTE_INSTALL_TIMEOUT: Duration = Duration::from_secs(240);
const MIN_RELEASE_ARCHIVE_BYTES: usize = 1024 * 1024;

/// Saved or active SSH server configuration (`SshConfig` in `contract.ts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshConfig {
    /// Stable UUID identifying this SSH server.
    pub id: String,
    /// User-entered SSH target string (e.g. `ssh user@host` or `-p 2222 user@host`).
    pub target: String,
    /// Optional friendly display name.
    pub name: String,
}

/// Active HTTP endpoint for a ready SSH server (`SshHttp` in `contract.ts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshHttp {
    /// Loopback HTTP origin routed through the authenticated reverse proxy to the SSH tunnel.
    pub url: String,
    /// Remote service password for API clients and cross-device backend requests.
    pub password: String,
}

/// Interactive `SSH_ASKPASS` prompt (`SshPrompt` in `contract.ts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshPrompt {
    /// Unique prompt identifier for fencing answers.
    pub id: String,
    /// Prompt text emitted by `ssh`.
    pub text: String,
    /// True when `ssh` expects a yes/no confirmation (e.g. host key check).
    pub confirm: bool,
}

/// Lifecycle stage of an SSH server (`SshStage` in `contract.ts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SshStage {
    Disconnected,
    Connecting,
    Ready,
    Authentication,
    Incompatible,
    Failed,
}

/// Typed SSH failure codes (`SshError` in `contract.ts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SshErrorCode {
    Connection,
    Input,
    Platform,
    Version,
    Install,
    Service,
    HostKey,
    SshMissing,
    Unpublished,
}

/// Public renderer view of one SSH server (`SshItem` in `contract.ts`).
#[derive(Debug, Clone, Serialize)]
pub struct SshItem {
    /// Server configuration.
    pub config: SshConfig,
    /// Whether this server is persisted in desktop storage.
    pub saved: bool,
    /// Resolved `user@hostname:port` from `ssh -G`, if known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    /// Current connection stage.
    pub stage: SshStage,
    /// HTTP endpoint, populated only when `stage == SshStage::Ready`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http: Option<SshHttp>,
    /// Active interactive askpass prompt, if awaiting user input.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<SshPrompt>,
    /// True when another window owns authentication (single-window Tauri host omits this).
    #[serde(
        rename = "authenticatingElsewhere",
        skip_serializing_if = "Option::is_none"
    )]
    pub authenticating_elsewhere: Option<bool>,
    /// True when a failed saved server is scheduled for automatic reconnection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retrying: Option<bool>,
    /// Human-readable status/error detail string.
    pub detail: String,
    /// Structured error code when `stage == SshStage::Failed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<SshErrorCode>,
}

/// Complete state payload pushed to the renderer (`SshState` in `contract.ts`).
#[derive(Debug, Clone, Serialize)]
pub struct SshStatePayload {
    /// Ordered list of saved and transient SSH servers.
    pub servers: Vec<SshItem>,
    /// Monotonically increasing revision so callers can wait for admitted transitions.
    pub revision: u64,
}

/// Live SSH connection metadata exposed for sibling main-process plugins (e.g. remote VS Code).
#[derive(Debug, Clone)]
pub struct SshLiveConnection {
    /// Server ID.
    pub id: String,
    /// Server display name.
    pub name: String,
    /// Target string.
    pub target: String,
    /// Parsed SSH host operand.
    pub host: String,
    /// Parsed SSH arguments including `ControlPath` when multiplexed.
    pub ssh_args: Vec<String>,
    /// Active Unix `ControlMaster` socket path, if present.
    pub control_path: Option<PathBuf>,
}

/// Parsed and validated SSH target specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedTarget {
    pub(crate) host: String,
    pub(crate) args: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct RemoteRegistration {
    pub(crate) url: String,
    pub(crate) password: String,
    #[serde(default)]
    pub(crate) version: String,
    #[serde(default)]
    pub(crate) pid: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RemoteAddress {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) password: String,
    pub(crate) version: String,
}

#[derive(Debug)]
pub(crate) struct SshAttemptFailure {
    pub(crate) code: SshErrorCode,
    pub(crate) detail: String,
}

impl SshAttemptFailure {
    pub(crate) fn new(code: SshErrorCode, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }
}

struct ServerEntry {
    config: SshConfig,
    saved_config: Option<SshConfig>,
    destination: Option<String>,
    stage: SshStage,
    http: Option<SshHttp>,
    prompt: Option<SshPrompt>,
    retrying: bool,
    failures: u32,
    detail: String,
    error: Option<SshErrorCode>,
    active_attempt: Option<u64>,
    interactive: bool,
    target_version: Option<String>,
    live_connection: Option<SshLiveConnection>,
}

impl ServerEntry {
    fn from_saved(config: SshConfig) -> Self {
        Self {
            saved_config: Some(config.clone()),
            config,
            destination: None,
            stage: SshStage::Disconnected,
            http: None,
            prompt: None,
            retrying: false,
            failures: 0,
            detail: String::new(),
            error: None,
            active_attempt: None,
            interactive: false,
            target_version: None,
            live_connection: None,
        }
    }

    fn to_item(&self) -> SshItem {
        let http = if self.stage == SshStage::Ready {
            self.http.clone()
        } else {
            None
        };
        let prompt = if self.stage == SshStage::Authentication {
            self.prompt.clone()
        } else {
            None
        };
        let retrying = if self.stage == SshStage::Failed && self.retrying {
            Some(true)
        } else {
            None
        };
        let error = if self.stage == SshStage::Failed {
            self.error
        } else {
            None
        };

        SshItem {
            config: self.config.clone(),
            saved: self.saved_config.is_some(),
            destination: self.destination.clone(),
            stage: self.stage,
            http,
            prompt,
            authenticating_elsewhere: None,
            retrying,
            detail: self.detail.clone(),
            error,
        }
    }
}

struct ActiveAttempt {
    attempt: u64,
    cancel_tx: Option<oneshot::Sender<()>>,
    responders: Arc<Mutex<HashMap<String, oneshot::Sender<String>>>>,
    task: JoinHandle<()>,
}

pub(crate) struct SshInner {
    revision: u64,
    issued_attempt: u64,
    order: Vec<String>,
    servers: HashMap<String, ServerEntry>,
    active: HashMap<String, ActiveAttempt>,
    retry_timers: HashMap<String, JoinHandle<()>>,
}

impl SshInner {
    fn snapshot(&self) -> SshStatePayload {
        let servers = self
            .order
            .iter()
            .filter_map(|id| self.servers.get(id).map(ServerEntry::to_item))
            .collect();
        SshStatePayload {
            servers,
            revision: self.revision,
        }
    }

    fn saved_configs(&self) -> Vec<SshConfig> {
        self.order
            .iter()
            .filter_map(|id| {
                self.servers
                    .get(id)
                    .and_then(|entry| entry.saved_config.clone())
            })
            .collect()
    }

    fn bump_revision(&mut self) -> u64 {
        self.revision = self.revision.saturating_add(1);
        self.revision
    }
}

/// Manages SSH servers, multiplexed tunnels, loopback proxies, and askpass prompts.
pub struct SshHost {
    storage: Arc<DesktopStorage>,
    inner: Arc<Mutex<SshInner>>,
    notify: Arc<Notify>,
}

impl SshHost {
    /// Creates an `SshHost` preloaded from `storage`, importing saved Electron SSH servers once
    /// if `pigu-tauri.db` has none yet.
    #[must_use]
    pub fn new(storage: Arc<DesktopStorage>) -> Self {
        let configs = load_or_import_saved_servers(&storage);
        let mut order = Vec::with_capacity(configs.len());
        let mut servers = HashMap::with_capacity(configs.len());

        for cfg in configs {
            if !servers.contains_key(&cfg.id) {
                order.push(cfg.id.clone());
                servers.insert(cfg.id.clone(), ServerEntry::from_saved(cfg));
            }
        }

        Self {
            storage,
            inner: Arc::new(Mutex::new(SshInner {
                revision: 1,
                issued_attempt: 0,
                order,
                servers,
                active: HashMap::new(),
                retry_timers: HashMap::new(),
            })),
            notify: Arc::new(Notify::new()),
        }
    }

    /// Returns a snapshot of the current SSH plugin state for `PluginSubscribe`.
    #[must_use]
    pub fn state_snapshot(&self) -> SshStatePayload {
        self.inner.lock().map_or_else(
            |_| SshStatePayload {
                servers: Vec::new(),
                revision: 0,
            },
            |guard| guard.snapshot(),
        )
    }

    /// Returns live SSH connection info for a ready server (if connected).
    #[must_use]
    pub fn live_connection(&self, id: &str) -> Option<SshLiveConnection> {
        let guard = self.inner.lock().ok()?;
        let entry = guard.servers.get(id)?;
        if entry.stage != SshStage::Ready {
            return None;
        }
        entry.live_connection.clone()
    }

    /// Dispatches a `PluginCall` request targeted at `ipc = "ssh"`.
    pub async fn handle_call(
        &self,
        app: &AppHandle,
        method: &str,
        input: Value,
    ) -> DesktopResult<Value> {
        match method {
            "start" => {
                #[derive(Deserialize)]
                struct Req {
                    id: String,
                    target: String,
                    name: String,
                    #[serde(default)]
                    replace: bool,
                    #[serde(default)]
                    background: bool,
                }
                let req: Req = serde_json::from_value(input)?;
                let rev = self.start(
                    app,
                    SshConfig {
                        id: req.id,
                        target: req.target,
                        name: req.name,
                    },
                    req.replace,
                    req.background,
                )?;
                Ok(json!(rev))
            }
            "resolve" => {
                #[derive(Deserialize)]
                struct Req {
                    id: String,
                }
                let req: Req = serde_json::from_value(input)?;
                let http = self.resolve(app, &req.id).await;
                Ok(match http {
                    Some(endpoint) => serde_json::to_value(endpoint)?,
                    None => Value::Null,
                })
            }
            "respond" => {
                #[derive(Deserialize)]
                struct Req {
                    id: String,
                    prompt: String,
                    value: String,
                }
                let req: Req = serde_json::from_value(input)?;
                self.respond(&req.id, &req.prompt, req.value);
                Ok(Value::Null)
            }
            "cancel" => {
                #[derive(Deserialize)]
                struct Req {
                    id: String,
                }
                let req: Req = serde_json::from_value(input)?;
                self.cancel(app, &req.id);
                Ok(Value::Null)
            }
            "forget" => {
                #[derive(Deserialize)]
                struct Req {
                    id: String,
                }
                let req: Req = serde_json::from_value(input)?;
                self.forget(app, &req.id);
                Ok(Value::Null)
            }
            "checkUpdate" => {
                #[derive(Deserialize)]
                struct Req {
                    id: String,
                    #[serde(rename = "currentVersion")]
                    current_version: Option<String>,
                }
                let req: Req = serde_json::from_value(input)?;
                let result = self
                    .check_update(&req.id, req.current_version.as_deref())
                    .await;
                Ok(result)
            }
            "setTargetVersion" => {
                #[derive(Deserialize)]
                struct Req {
                    id: String,
                    version: Option<String>,
                }
                let req: Req = serde_json::from_value(input)?;
                self.set_target_version(&req.id, req.version);
                Ok(Value::Null)
            }
            other => Err(DesktopError::Plugin {
                code: "method".into(),
                message: format!("unknown ssh plugin method `{other}`"),
            }),
        }
    }

    /// Starts (or joins/replaces) an SSH connection attempt for `config`.
    fn start(
        &self,
        app: &AppHandle,
        config: SshConfig,
        replace: bool,
        background: bool,
    ) -> DesktopResult<u64> {
        let mut to_save: Option<Vec<SshConfig>> = None;

        let (rev, snapshot, to_cancel) = {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| DesktopError::Sidecar("ssh state mutex poisoned".into()))?;

            // Cancel any pending auto-retry timer for this server.
            if let Some(timer) = guard.retry_timers.remove(&config.id) {
                timer.abort();
            }

            let exists = guard.servers.contains_key(&config.id);
            if !exists {
                guard.order.push(config.id.clone());
                guard.servers.insert(
                    config.id.clone(),
                    ServerEntry {
                        config: config.clone(),
                        saved_config: None,
                        destination: None,
                        stage: SshStage::Disconnected,
                        http: None,
                        prompt: None,
                        retrying: false,
                        failures: 0,
                        detail: String::new(),
                        error: None,
                        active_attempt: None,
                        interactive: !background,
                        target_version: None,
                        live_connection: None,
                    },
                );
            }

            let can_reuse = guard.servers.get(&config.id).is_some_and(|entry| {
                !replace
                    && entry.config.target == config.target
                    && matches!(entry.stage, SshStage::Ready | SshStage::Connecting)
            });

            if can_reuse {
                if let Some(entry) = guard.servers.get_mut(&config.id) {
                    if !background {
                        entry.interactive = true;
                    }
                    if entry.config.name != config.name {
                        entry.config.name.clone_from(&config.name);
                        if entry.saved_config.is_some() {
                            entry.saved_config = Some(entry.config.clone());
                            to_save = Some(guard.saved_configs());
                        }
                    }
                }
                let rev = guard.bump_revision();
                (rev, guard.snapshot(), None)
            } else {
                // Start a fresh attempt, cancelling any prior attempt for this server ID.
                let prev = guard.active.remove(&config.id);
                guard.issued_attempt = guard.issued_attempt.saturating_add(1);
                let attempt = guard.issued_attempt;

                if let Some(entry) = guard.servers.get_mut(&config.id) {
                    entry.config = config.clone();
                    entry.stage = SshStage::Connecting;
                    entry.http = None;
                    entry.prompt = None;
                    entry.retrying = false;
                    entry.detail.clear();
                    entry.error = None;
                    entry.active_attempt = Some(attempt);
                    entry.interactive = !background;
                    entry.live_connection = None;
                }

                let responders: Arc<Mutex<HashMap<String, oneshot::Sender<String>>>> =
                    Arc::new(Mutex::new(HashMap::new()));
                let (cancel_tx, cancel_rx) = oneshot::channel::<()>();

                let task_ctx = AttemptTaskCtx {
                    app: app.clone(),
                    storage: Arc::clone(&self.storage),
                    inner: Arc::clone(&self.inner),
                    notify: Arc::clone(&self.notify),
                    responders: Arc::clone(&responders),
                };
                let task_config = config.clone();
                let task = tokio::spawn(async move {
                    run_attempt(task_ctx, task_config, attempt, replace, cancel_rx).await;
                });

                guard.active.insert(
                    config.id,
                    ActiveAttempt {
                        attempt,
                        cancel_tx: Some(cancel_tx),
                        responders,
                        task,
                    },
                );

                let rev = guard.bump_revision();
                (rev, guard.snapshot(), prev)
            }
        };

        if let Some(saved) = to_save {
            persist_saved_servers(&self.storage, &saved);
        }
        if let Some(prev) = to_cancel {
            stop_attempt_handle(prev);
        }
        emit_state(app, &snapshot);
        self.notify.notify_waiters();
        Ok(rev)
    }

    /// Waits for `id` to become ready (with a live health probe if already ready), or returns
    /// `None` if it settles to a non-resolvable state.
    async fn resolve(&self, app: &AppHandle, id: &str) -> Option<SshHttp> {
        loop {
            let notified = self.notify.notified();
            let state_action = {
                let Ok(guard) = self.inner.lock() else {
                    return None;
                };
                let entry = guard.servers.get(id)?;
                match entry.stage {
                    SshStage::Ready => entry
                        .http
                        .clone()
                        .map(|http| (ResolveCheck::Probe(http), entry.active_attempt)),
                    SshStage::Connecting => Some((ResolveCheck::Wait, entry.active_attempt)),
                    SshStage::Failed if entry.retrying => {
                        Some((ResolveCheck::Wait, entry.active_attempt))
                    }
                    SshStage::Disconnected
                    | SshStage::Authentication
                    | SshStage::Incompatible
                    | SshStage::Failed => Some((ResolveCheck::Unavailable, entry.active_attempt)),
                }
            };

            match state_action {
                Some((ResolveCheck::Probe(http), attempt)) => {
                    if check_health(&http).await {
                        return Some(http);
                    }
                    // Tunnel became unhealthy; trigger failure + retry if still the active attempt.
                    if let Some(attempt_id) = attempt {
                        fail_attempt(
                            app,
                            &self.storage,
                            &self.inner,
                            &self.notify,
                            id,
                            attempt_id,
                            SshAttemptFailure::new(
                                SshErrorCode::Connection,
                                "SSH tunnel health check failed",
                            ),
                        );
                    }
                }
                Some((ResolveCheck::Wait, _)) => {
                    notified.await;
                }
                Some((ResolveCheck::Unavailable, _)) | None => return None,
            }
        }
    }

    fn respond(&self, id: &str, prompt_id: &str, value: String) {
        let responders = {
            let Ok(guard) = self.inner.lock() else {
                return;
            };
            guard.active.get(id).map(|a| Arc::clone(&a.responders))
        };
        if let Some(map) = responders
            && let Ok(mut guard) = map.lock()
            && let Some(tx) = guard.remove(prompt_id)
        {
            let _ = tx.send(value);
        }
    }

    fn cancel(&self, app: &AppHandle, id: &str) {
        let (cancelled_handle, snapshot) = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            if let Some(timer) = guard.retry_timers.remove(id) {
                timer.abort();
            }
            let handle = guard.active.remove(id);

            let should_remove = guard
                .servers
                .get(id)
                .is_some_and(|entry| entry.saved_config.is_none());

            if should_remove {
                guard.servers.remove(id);
                guard.order.retain(|existing| existing != id);
            } else if let Some(entry) = guard.servers.get_mut(id) {
                if let Some(saved) = entry.saved_config.clone() {
                    entry.config = saved;
                }
                entry.stage = SshStage::Disconnected;
                entry.http = None;
                entry.prompt = None;
                entry.retrying = false;
                entry.detail.clear();
                entry.error = None;
                entry.active_attempt = None;
                entry.live_connection = None;
            }
            guard.bump_revision();
            (handle, guard.snapshot())
        };

        if let Some(handle) = cancelled_handle {
            stop_attempt_handle(handle);
        }
        emit_state(app, &snapshot);
        self.notify.notify_waiters();
    }

    fn forget(&self, app: &AppHandle, id: &str) {
        let cancelled_handle: Option<ActiveAttempt>;
        let saved: Vec<SshConfig>;
        let snapshot: SshStatePayload;

        {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            if let Some(timer) = guard.retry_timers.remove(id) {
                timer.abort();
            }
            cancelled_handle = guard.active.remove(id);
            guard.servers.remove(id);
            guard.order.retain(|existing| existing != id);
            saved = guard.saved_configs();
            guard.bump_revision();
            snapshot = guard.snapshot();
        }

        if let Some(handle) = cancelled_handle {
            stop_attempt_handle(handle);
        }
        persist_saved_servers(&self.storage, &saved);
        emit_state(app, &snapshot);
        self.notify.notify_waiters();
    }

    fn set_target_version(&self, id: &str, version: Option<String>) {
        if let Ok(mut guard) = self.inner.lock()
            && let Some(entry) = guard.servers.get_mut(id)
        {
            entry.target_version = version.and_then(|v| clean_release_semver(&v));
        }
    }

    async fn check_update(&self, id: &str, current_version: Option<&str>) -> Value {
        let clean_current = current_version.and_then(clean_release_semver);
        let ready_http = {
            let Ok(guard) = self.inner.lock() else {
                return json!({ "status": "offline" });
            };
            guard.servers.get(id).and_then(|entry| {
                if entry.stage == SshStage::Ready {
                    entry.http.clone()
                } else {
                    None
                }
            })
        };

        let Some(http) = ready_http else {
            return match clean_current {
                Some(ver) => json!({ "status": "offline", "currentVersion": ver }),
                None => json!({ "status": "offline" }),
            };
        };

        let probed_current = match clean_current {
            Some(ver) => Some(ver),
            None => probe_health_version(&http).await,
        };
        let Some(current) = probed_current else {
            return json!({ "status": "offline" });
        };

        let Some(latest) = probe_latest_github_release().await else {
            return json!({ "status": "offline", "currentVersion": current });
        };

        let status = if compare_semver(&current, &latest).is_lt() {
            "available"
        } else {
            "up-to-date"
        };
        json!({
            "status": status,
            "currentVersion": current,
            "latestVersion": latest,
        })
    }

    /// Cleanly terminates every active SSH tunnel, proxy, and `ControlMaster` on app exit.
    pub async fn shutdown(&self) {
        let handles: Vec<ActiveAttempt> = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            for (_, timer) in guard.retry_timers.drain() {
                timer.abort();
            }
            guard.active.drain().map(|(_, h)| h).collect()
        };

        for mut handle in handles {
            if let Some(tx) = handle.cancel_tx.take() {
                let _ = tx.send(());
            }
            let _ = tokio::time::timeout(Duration::from_secs(2), &mut handle.task).await;
            handle.task.abort();
        }
        self.notify.notify_waiters();
    }
}

enum ResolveCheck {
    Probe(SshHttp),
    Wait,
    Unavailable,
}

#[derive(Clone)]
pub(crate) struct AttemptTaskCtx {
    pub(crate) app: AppHandle,
    pub(crate) storage: Arc<DesktopStorage>,
    pub(crate) inner: Arc<Mutex<SshInner>>,
    pub(crate) notify: Arc<Notify>,
    pub(crate) responders: Arc<Mutex<HashMap<String, oneshot::Sender<String>>>>,
}

/// Checks whether `attempt` is interactive; if running in background, pauses cleanly in
/// `SshStage::Authentication` and returns `false`.
pub(crate) fn pause_for_background_auth(ctx: &AttemptTaskCtx, id: &str, attempt: u64) -> bool {
    let interactive = {
        let Ok(guard) = ctx.inner.lock() else {
            return false;
        };
        guard
            .servers
            .get(id)
            .is_some_and(|entry| entry.active_attempt == Some(attempt) && entry.interactive)
    };
    if interactive {
        return true;
    }

    let snapshot = {
        let Ok(mut guard) = ctx.inner.lock() else {
            return false;
        };
        let Some(entry) = guard.servers.get_mut(id) else {
            return false;
        };
        if entry.active_attempt != Some(attempt) {
            return false;
        }
        entry.stage = SshStage::Authentication;
        entry.prompt = None;
        entry.active_attempt = None;
        guard.bump_revision();
        guard.snapshot()
    };
    emit_state(&ctx.app, &snapshot);
    ctx.notify.notify_waiters();
    false
}

fn stop_attempt_handle(mut handle: ActiveAttempt) {
    if let Some(tx) = handle.cancel_tx.take() {
        let _ = tx.send(());
    }
    // Give the task a moment to run clean teardown; spawn a watcher to abort if stuck.
    tokio::spawn(async move {
        let _ = tokio::time::timeout(Duration::from_secs(2), &mut handle.task).await;
        handle.task.abort();
    });
}

/// Runs the full SSH connect -> discover -> tunnel -> proxy -> monitor lifecycle for one attempt.
async fn run_attempt(
    ctx: AttemptTaskCtx,
    config: SshConfig,
    attempt: u64,
    replace: bool,
    cancel_rx: oneshot::Receiver<()>,
) {
    #[cfg(target_os = "android")]
    {
        crate::ssh_native::run_native_attempt(ctx, config, attempt, replace, cancel_rx).await;
    }
    #[cfg(not(target_os = "android"))]
    {
        if std::env::var("PIGU_SSH_NATIVE").is_ok_and(|v| v == "1") {
            crate::ssh_native::run_native_attempt(ctx, config, attempt, replace, cancel_rx).await;
            return;
        }
        run_openssh_attempt(ctx, config, attempt, replace, cancel_rx).await;
    }
}

#[cfg(not(target_os = "android"))]
async fn run_openssh_attempt(
    ctx: AttemptTaskCtx,
    config: SshConfig,
    attempt: u64,
    replace: bool,
    mut cancel_rx: oneshot::Receiver<()>,
) {
    let total_start = Instant::now();
    let id = config.id.clone();

    let mut target = match parse_target(&config.target) {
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

    // Prepare private temp directory for ControlMaster socket (short path on Unix to stay
    // well below macOS's 104-byte sockaddr_un sun_path limit).
    let control_dir = create_control_dir();
    let control_path = control_dir.as_ref().map(|dir| dir.join("s"));

    #[cfg(unix)]
    if let Some(ref ctrl) = control_path {
        let mut mux_args = vec![
            "-o".to_owned(),
            "ControlMaster=auto".to_owned(),
            "-o".to_owned(),
            "ControlPersist=60".to_owned(),
            "-o".to_owned(),
            format!("ControlPath={}", ctrl.display()),
        ];
        mux_args.append(&mut target.args);
        target.args = mux_args;
    }

    // Start local loopback SSH_ASKPASS server so interactive password/host-key prompts work
    // natively via our own executable without Node/Bun.
    let askpass = match start_askpass_server(&ctx, &id, attempt).await {
        Ok(server) => server,
        Err(failure) => {
            cleanup_control_master(
                control_path.as_deref(),
                control_dir.as_deref(),
                &target.host,
            )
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

    // Step 1: Resolve destination locally with `ssh -G` (~5-15ms, no network).
    let cfg_start = Instant::now();
    if let Some(destination) = resolve_ssh_destination(&target).await {
        update_destination(&ctx.app, &ctx.inner, &id, attempt, destination);
    }
    let ssh_config_ms = cfg_start.elapsed().as_millis();

    // Check if cancelled before network I/O.
    if cancel_rx.try_recv().is_ok() || !is_attempt_current(&ctx.inner, &id, attempt) {
        askpass.shutdown();
        cleanup_control_master(
            control_path.as_deref(),
            control_dir.as_deref(),
            &target.host,
        )
        .await;
        return;
    }

    // Capture any requested remote upgrade target version for this attempt.
    let target_version = ctx.inner.lock().ok().and_then(|guard| {
        guard
            .servers
            .get(&id)
            .and_then(|entry| entry.target_version.clone())
    });

    // Step 2: Run single-RTT remote discovery & service check/start/upgrade (`sh -s`).
    let discover_start = Instant::now();
    let discover_fut = discover_or_upgrade_remote_service(
        &target,
        &askpass.env,
        replace,
        target_version.as_deref(),
    );
    let remote = tokio::select! {
        biased;
        _ = &mut cancel_rx => {
            askpass.shutdown();
            cleanup_control_master(control_path.as_deref(), control_dir.as_deref(), &target.host).await;
            return;
        }
        res = discover_fut => match res {
            Ok(addr) => addr,
            Err(failure) => {
                let auth_paused = is_paused_for_auth(&ctx.inner, &id, attempt);
                askpass.shutdown();
                cleanup_control_master(control_path.as_deref(), control_dir.as_deref(), &target.host).await;
                if !auth_paused {
                    fail_attempt(&ctx.app, &ctx.storage, &ctx.inner, &ctx.notify, &id, attempt, failure);
                }
                return;
            }
        }
    };
    let discover_ms = discover_start.elapsed().as_millis();

    // Step 3: Allocate local tunnel port, spawn SSH `-L` tunnel reusing ControlMaster, and wrap
    // behind our Rust loopback reverse proxy (CORS + Basic Auth injection).
    let tunnel_start = Instant::now();
    let Some(tunnel_port) = allocate_free_loopback_port() else {
        askpass.shutdown();
        cleanup_control_master(
            control_path.as_deref(),
            control_dir.as_deref(),
            &target.host,
        )
        .await;
        fail_attempt(
            &ctx.app,
            &ctx.storage,
            &ctx.inner,
            &ctx.notify,
            &id,
            attempt,
            SshAttemptFailure::new(SshErrorCode::Connection, "failed to bind local tunnel port"),
        );
        return;
    };

    let mut tunnel_child = match spawn_tunnel(&target, tunnel_port, &remote, &askpass.env) {
        Ok(child) => child,
        Err(failure) => {
            askpass.shutdown();
            cleanup_control_master(
                control_path.as_deref(),
                control_dir.as_deref(),
                &target.host,
            )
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

    // Keep tunnel stdin handle alive; dropping it cleanly ends remote `cat >/dev/null`.
    let tunnel_stdin = tunnel_child.stdin.take();
    let stderr_tail = Arc::new(Mutex::new(String::new()));
    if let Some(stderr) = tunnel_child.stderr.take() {
        let tail_ref = Arc::clone(&stderr_tail);
        tokio::spawn(async move {
            let mut reader = stderr;
            let mut buf = [0_u8; 2048];
            while let Ok(n) = reader.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let text = String::from_utf8_lossy(&buf[..n]);
                if let Ok(mut guard) = tail_ref.lock() {
                    guard.push_str(&text);
                    if guard.len() > 8192 {
                        let start = guard.len().saturating_sub(8192);
                        let trimmed = guard.split_off(start);
                        *guard = trimmed;
                    }
                }
            }
        });
    }

    let basic_auth = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("opencode:{}", remote.password))
    );
    let mut proxy = match spawn_loopback_proxy(ProxyConfig {
        upstream_origin: format!("http://127.0.0.1:{tunnel_port}"),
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
            drop(tunnel_stdin);
            let _ = tunnel_child.kill().await;
            askpass.shutdown();
            cleanup_control_master(
                control_path.as_deref(),
                control_dir.as_deref(),
                &target.host,
            )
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

    // Wait for `/api/info` through the proxy + tunnel, racing against tunnel exit & cancellation.
    let wait_outcome = tokio::select! {
        biased;
        _ = &mut cancel_rx => WaitOutcome::Cancelled,
        status = tunnel_child.wait() => WaitOutcome::TunnelExited(status.ok().and_then(|s| s.code())),
        ready = wait_until_ready(tunnel_port, &http, &ctx.inner, &id, attempt) => {
            if ready { WaitOutcome::Ready } else { WaitOutcome::Timeout }
        }
    };

    match wait_outcome {
        WaitOutcome::Cancelled => {
            proxy.stop();
            drop(tunnel_stdin);
            let _ = tunnel_child.kill().await;
            askpass.shutdown();
            cleanup_control_master(
                control_path.as_deref(),
                control_dir.as_deref(),
                &target.host,
            )
            .await;
            return;
        }
        WaitOutcome::TunnelExited(code) => {
            proxy.stop();
            drop(tunnel_stdin);
            askpass.shutdown();
            cleanup_control_master(
                control_path.as_deref(),
                control_dir.as_deref(),
                &target.host,
            )
            .await;
            let detail = stderr_tail
                .lock()
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("SSH tunnel exited ({code:?})"));
            let err_code = classify_ssh_stderr(&detail);
            fail_attempt(
                &ctx.app,
                &ctx.storage,
                &ctx.inner,
                &ctx.notify,
                &id,
                attempt,
                SshAttemptFailure::new(err_code, detail),
            );
            return;
        }
        WaitOutcome::Timeout => {
            proxy.stop();
            drop(tunnel_stdin);
            let _ = tunnel_child.kill().await;
            askpass.shutdown();
            cleanup_control_master(
                control_path.as_deref(),
                control_dir.as_deref(),
                &target.host,
            )
            .await;
            let detail = stderr_tail
                .lock()
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    "Timed out waiting for remote Pigu service via SSH tunnel".into()
                });
            fail_attempt(
                &ctx.app,
                &ctx.storage,
                &ctx.inner,
                &ctx.notify,
                &id,
                attempt,
                SshAttemptFailure::new(SshErrorCode::Service, detail),
            );
            return;
        }
        WaitOutcome::Ready => {}
    }

    let tunnel_ready_ms = tunnel_start.elapsed().as_millis();
    let total_ms = total_start.elapsed().as_millis();

    info!(
        id = %id,
        name = %config.name,
        host = %target.host,
        remote_version = %remote.version,
        proxy_url = %http.url,
        tunnel_port,
        ssh_config_ms,
        discover_ms,
        tunnel_ready_ms,
        total_ms,
        "SSH server ready"
    );

    let live_conn = SshLiveConnection {
        id: id.clone(),
        name: config.name.clone(),
        target: config.target.clone(),
        host: target.host.clone(),
        ssh_args: ssh_base_args(&target),
        control_path: control_path.clone(),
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

    // Stay alive monitoring the SSH tunnel until cancelled or the tunnel drops.
    let drop_code = tokio::select! {
        biased;
        _ = &mut cancel_rx => None,
        status = tunnel_child.wait() => Some(status.ok().and_then(|s| s.code())),
    };

    proxy.stop();
    drop(tunnel_stdin);
    let _ = tunnel_child.kill().await;
    askpass.shutdown();
    cleanup_control_master(
        control_path.as_deref(),
        control_dir.as_deref(),
        &target.host,
    )
    .await;

    if let Some(exit_code) = drop_code
        && is_attempt_current(&ctx.inner, &id, attempt)
    {
        let detail = stderr_tail
            .lock()
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("SSH tunnel disconnected ({exit_code:?})"));
        warn!(id = %id, detail = %detail, "SSH tunnel dropped; triggering reconnect");
        fail_attempt(
            &ctx.app,
            &ctx.storage,
            &ctx.inner,
            &ctx.notify,
            &id,
            attempt,
            SshAttemptFailure::new(SshErrorCode::Connection, detail),
        );
    }
}

#[cfg(not(target_os = "android"))]
enum WaitOutcome {
    Ready,
    Timeout,
    Cancelled,
    TunnelExited(Option<i32>),
}

pub(crate) fn is_attempt_current(inner: &Arc<Mutex<SshInner>>, id: &str, attempt: u64) -> bool {
    inner.lock().is_ok_and(|guard| {
        guard
            .servers
            .get(id)
            .is_some_and(|entry| entry.active_attempt == Some(attempt))
    })
}

pub(crate) fn is_paused_for_auth(inner: &Arc<Mutex<SshInner>>, id: &str, attempt: u64) -> bool {
    inner.lock().is_ok_and(|guard| {
        guard.servers.get(id).is_some_and(|entry| {
            entry.stage == SshStage::Authentication
                && entry.prompt.is_none()
                && entry.active_attempt != Some(attempt)
        })
    })
}

pub(crate) fn current_target_version(inner: &Arc<Mutex<SshInner>>, id: &str) -> Option<String> {
    inner.lock().ok().and_then(|guard| {
        guard
            .servers
            .get(id)
            .and_then(|entry| entry.target_version.clone())
    })
}

pub(crate) fn update_destination(
    app: &AppHandle,
    inner: &Arc<Mutex<SshInner>>,
    id: &str,
    attempt: u64,
    destination: String,
) {
    let snapshot = {
        let Ok(mut guard) = inner.lock() else {
            return;
        };
        let Some(entry) = guard.servers.get_mut(id) else {
            return;
        };
        if entry.active_attempt != Some(attempt) {
            return;
        }
        if entry.destination.as_deref() == Some(destination.as_str()) {
            return;
        }
        entry.destination = Some(destination);
        guard.bump_revision();
        guard.snapshot()
    };
    emit_state(app, &snapshot);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn mark_ready(
    app: &AppHandle,
    storage: &Arc<DesktopStorage>,
    inner: &Arc<Mutex<SshInner>>,
    notify: &Arc<Notify>,
    id: &str,
    attempt: u64,
    http: SshHttp,
    live_conn: SshLiveConnection,
) {
    let (snapshot, saved_to_persist) = {
        let Ok(mut guard) = inner.lock() else {
            return;
        };
        let Some(entry) = guard.servers.get_mut(id) else {
            return;
        };
        if entry.active_attempt != Some(attempt) {
            return;
        }
        let changed_saved = entry.saved_config.as_ref() != Some(&entry.config);
        entry.saved_config = Some(entry.config.clone());
        entry.stage = SshStage::Ready;
        entry.http = Some(http);
        entry.prompt = None;
        entry.retrying = false;
        entry.failures = 0;
        entry.detail.clear();
        entry.error = None;
        entry.target_version = None;
        entry.live_connection = Some(live_conn);
        guard.bump_revision();
        let saved = if changed_saved {
            Some(guard.saved_configs())
        } else {
            None
        };
        (guard.snapshot(), saved)
    };

    if let Some(configs) = saved_to_persist {
        persist_saved_servers(storage, &configs);
    }
    emit_state(app, &snapshot);
    notify.notify_waiters();
}

pub(crate) fn fail_attempt(
    app: &AppHandle,
    storage: &Arc<DesktopStorage>,
    inner: &Arc<Mutex<SshInner>>,
    notify: &Arc<Notify>,
    id: &str,
    attempt: u64,
    failure: SshAttemptFailure,
) {
    let mut schedule_retry: Option<SshConfig> = None;
    let snapshot: SshStatePayload;

    {
        let Ok(mut guard) = inner.lock() else {
            return;
        };
        let Some(entry) = guard.servers.get_mut(id) else {
            return;
        };
        if entry.active_attempt != Some(attempt) {
            return;
        }

        let was_ready = entry.stage == SshStage::Ready;
        entry.failures = if was_ready {
            1
        } else {
            entry.failures.saturating_add(1)
        };
        entry.stage = SshStage::Failed;
        entry.http = None;
        entry.prompt = None;
        entry.detail = failure.detail;
        entry.error = Some(failure.code);
        entry.live_connection = None;

        let retryable_code = matches!(
            failure.code,
            SshErrorCode::Connection | SshErrorCode::Service
        );
        let can_retry =
            entry.saved_config.is_some() && retryable_code && entry.failures < SSH_RETRY_LIMIT;
        entry.retrying = can_retry;
        if can_retry {
            schedule_retry.clone_from(&entry.saved_config);
        }

        if let Some(active) = guard.active.get(id)
            && active.attempt == attempt
        {
            guard.active.remove(id);
        }

        guard.bump_revision();
        snapshot = guard.snapshot();
    }

    emit_state(app, &snapshot);
    notify.notify_waiters();

    if let Some(retry_cfg) = schedule_retry {
        let app_clone = app.clone();
        let storage_clone = Arc::clone(storage);
        let inner_clone = Arc::clone(inner);
        let notify_clone = Arc::clone(notify);
        let timer = tokio::spawn(async move {
            tokio::time::sleep(SSH_RETRY_DELAY).await;
            start_background_retry(
                &app_clone,
                &storage_clone,
                &inner_clone,
                &notify_clone,
                &retry_cfg,
                attempt,
            );
        });
        if let Ok(mut guard) = inner.lock()
            && let Some(prev) = guard.retry_timers.insert(id.to_owned(), timer)
        {
            prev.abort();
        }
    }
}

fn start_background_retry(
    app: &AppHandle,
    storage: &Arc<DesktopStorage>,
    inner: &Arc<Mutex<SshInner>>,
    notify: &Arc<Notify>,
    config: &SshConfig,
    failed_attempt: u64,
) {
    let snapshot = {
        let Ok(mut guard) = inner.lock() else {
            return;
        };
        guard.retry_timers.remove(&config.id);
        let should_retry = guard.servers.get(&config.id).is_some_and(|entry| {
            entry.stage == SshStage::Failed
                && entry.retrying
                && entry.active_attempt == Some(failed_attempt)
        });
        if !should_retry {
            return;
        }

        guard.issued_attempt = guard.issued_attempt.saturating_add(1);
        let next_attempt = guard.issued_attempt;

        if let Some(entry) = guard.servers.get_mut(&config.id) {
            entry.stage = SshStage::Connecting;
            entry.retrying = false;
            entry.error = None;
            entry.detail.clear();
            entry.active_attempt = Some(next_attempt);
            entry.interactive = false;
        }

        let responders: Arc<Mutex<HashMap<String, oneshot::Sender<String>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let (cancel_tx, cancel_rx) = oneshot::channel::<()>();

        let task_ctx = AttemptTaskCtx {
            app: app.clone(),
            storage: Arc::clone(storage),
            inner: Arc::clone(inner),
            notify: Arc::clone(notify),
            responders: Arc::clone(&responders),
        };
        let task_cfg = config.clone();
        let task = tokio::spawn(async move {
            run_attempt(task_ctx, task_cfg, next_attempt, false, cancel_rx).await;
        });

        guard.active.insert(
            config.id.clone(),
            ActiveAttempt {
                attempt: next_attempt,
                cancel_tx: Some(cancel_tx),
                responders,
                task,
            },
        );
        guard.bump_revision();
        guard.snapshot()
    };

    emit_state(app, &snapshot);
    notify.notify_waiters();
}

// ---- Native SSH_ASKPASS Server & Client ----

#[cfg(not(target_os = "android"))]
struct AskpassServer {
    env: Vec<(String, String)>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

#[cfg(not(target_os = "android"))]
impl AskpassServer {
    fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

#[cfg(not(target_os = "android"))]
#[derive(Deserialize)]
struct AskpassRequest {
    token: String,
    text: String,
    confirm: bool,
}

#[cfg(not(target_os = "android"))]
async fn start_askpass_server(
    ctx: &AttemptTaskCtx,
    id: &str,
    attempt: u64,
) -> Result<AskpassServer, SshAttemptFailure> {
    let exe = std::env::current_exe().map_err(|err| {
        SshAttemptFailure::new(
            SshErrorCode::Connection,
            format!("failed resolving askpass binary path: {err}"),
        )
    })?;

    let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|err| {
        SshAttemptFailure::new(
            SshErrorCode::Connection,
            format!("failed binding askpass listener: {err}"),
        )
    })?;
    let port = listener
        .local_addr()
        .map_err(|err| SshAttemptFailure::new(SshErrorCode::Connection, err.to_string()))?
        .port();

    let token = Uuid::new_v4().to_string();
    let display = std::env::var("DISPLAY")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "pigu".to_owned());

    let env = vec![
        ("SSH_ASKPASS".into(), exe.to_string_lossy().into_owned()),
        ("SSH_ASKPASS_REQUIRE".into(), "force".into()),
        ("DISPLAY".into(), display),
        (ASKPASS_MODE_ENV.into(), "1".into()),
        (ASKPASS_PORT_ENV.into(), port.to_string()),
        (ASKPASS_TOKEN_ENV.into(), token.clone()),
    ];

    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    let ctx_clone = ctx.clone();
    let server_id = id.to_owned();

    tokio::spawn(async move {
        loop {
            let stream = tokio::select! {
                biased;
                _ = &mut shutdown_rx => break,
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => stream,
                    Err(_) => break,
                }
            };

            let ctx_req = ctx_clone.clone();
            let req_id = server_id.clone();
            let expected_token = token.clone();
            tokio::spawn(async move {
                handle_askpass_connection(stream, &ctx_req, &req_id, attempt, &expected_token)
                    .await;
            });
        }
    });

    Ok(AskpassServer {
        env,
        shutdown_tx: Some(shutdown_tx),
    })
}

#[cfg(not(target_os = "android"))]
async fn handle_askpass_connection(
    mut stream: tokio::net::TcpStream,
    ctx: &AttemptTaskCtx,
    id: &str,
    attempt: u64,
    expected_token: &str,
) {
    let mut reader = TokioBufReader::new(&mut stream);
    let mut line = String::new();
    let read_res = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line)).await;
    if !matches!(read_res, Ok(Ok(n)) if n > 0 && line.len() <= 16_384) {
        return;
    }

    let Ok(req) = serde_json::from_str::<AskpassRequest>(line.trim()) else {
        return;
    };
    if req.token != expected_token {
        return;
    }

    // Check if this attempt is interactive; background restores pause cleanly in `authentication`.
    let interactive = {
        let Ok(guard) = ctx.inner.lock() else {
            return;
        };
        guard
            .servers
            .get(id)
            .is_some_and(|entry| entry.active_attempt == Some(attempt) && entry.interactive)
    };

    if !interactive {
        let snapshot = {
            let Ok(mut guard) = ctx.inner.lock() else {
                return;
            };
            let Some(entry) = guard.servers.get_mut(id) else {
                return;
            };
            if entry.active_attempt != Some(attempt) {
                return;
            }
            entry.stage = SshStage::Authentication;
            entry.prompt = None;
            entry.active_attempt = None;
            guard.bump_revision();
            guard.snapshot()
        };
        emit_state(&ctx.app, &snapshot);
        ctx.notify.notify_waiters();
        return;
    }

    let prompt_id = Uuid::new_v4().to_string();
    let (resp_tx, resp_rx) = oneshot::channel::<String>();

    if let Ok(mut map) = ctx.responders.lock() {
        map.insert(prompt_id.clone(), resp_tx);
    }

    let prompt_obj = SshPrompt {
        id: prompt_id.clone(),
        text: req.text,
        confirm: req.confirm,
    };
    set_prompt(&ctx.app, &ctx.inner, id, attempt, Some(prompt_obj));

    let answer = tokio::time::timeout(Duration::from_secs(300), resp_rx)
        .await
        .ok()
        .and_then(Result::ok);

    if let Ok(mut map) = ctx.responders.lock() {
        map.remove(&prompt_id);
    }
    set_prompt(&ctx.app, &ctx.inner, id, attempt, None);

    if let Some(value) = answer {
        let payload = json!({ "value": value }).to_string();
        let _ = stream.write_all(payload.as_bytes()).await;
        let _ = stream.flush().await;
    }
}

pub(crate) fn set_prompt(
    app: &AppHandle,
    inner: &Arc<Mutex<SshInner>>,
    id: &str,
    attempt: u64,
    prompt: Option<SshPrompt>,
) {
    let snapshot = {
        let Ok(mut guard) = inner.lock() else {
            return;
        };
        let Some(entry) = guard.servers.get_mut(id) else {
            return;
        };
        if entry.active_attempt != Some(attempt) {
            return;
        }
        if let Some(p) = prompt {
            entry.stage = SshStage::Authentication;
            entry.prompt = Some(p);
        } else {
            entry.prompt = None;
            if entry.stage == SshStage::Authentication {
                entry.stage = SshStage::Connecting;
            }
        }
        guard.bump_revision();
        guard.snapshot()
    };
    emit_state(app, &snapshot);
}

/// Fast synchronous `SSH_ASKPASS` helper mode invoked when `PIGU_SSH_ASKPASS_MODE` is set.
///
/// Runs before Tauri/Cocoa initialization (< 2ms) so `ssh` can prompt the Pigu UI directly
/// without any external Node/Bun/Python interpreter.
#[cfg(not(target_os = "android"))]
#[must_use]
pub(crate) fn maybe_run_askpass() -> Option<ExitCode> {
    std::env::var_os(ASKPASS_MODE_ENV)?;
    Some(run_askpass_client())
}

#[cfg(not(target_os = "android"))]
#[derive(Deserialize)]
struct AskpassReply {
    value: String,
}

#[cfg(not(target_os = "android"))]
fn run_askpass_client() -> ExitCode {
    let Ok(port_str) = std::env::var(ASKPASS_PORT_ENV) else {
        return ExitCode::FAILURE;
    };
    let Ok(port) = port_str.parse::<u16>() else {
        return ExitCode::FAILURE;
    };
    let Ok(token) = std::env::var(ASKPASS_TOKEN_ENV) else {
        return ExitCode::FAILURE;
    };

    let text = std::env::args().nth(1).unwrap_or_default();
    let confirm =
        std::env::var("SSH_ASKPASS_PROMPT").is_ok_and(|v| v.eq_ignore_ascii_case("confirm"));

    let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) else {
        return ExitCode::FAILURE;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(310)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let req_line = format!(
        "{}\n",
        json!({
            "token": token,
            "text": text,
            "confirm": confirm,
        })
    );
    if stream.write_all(req_line.as_bytes()).is_err() || stream.flush().is_err() {
        return ExitCode::FAILURE;
    }

    let mut reader = BufReader::new(stream);
    let mut raw = String::new();
    if reader.read_line(&mut raw).is_err() || raw.trim().is_empty() {
        return ExitCode::FAILURE;
    }

    let Ok(reply) = serde_json::from_str::<AskpassReply>(raw.trim()) else {
        return ExitCode::FAILURE;
    };

    let mut stdout = std::io::stdout().lock();
    if writeln!(stdout, "{}", reply.value).is_err() || stdout.flush().is_err() {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

// ---- SSH Subprocess Helpers ----

#[cfg(not(target_os = "android"))]
pub(crate) fn ssh_executable() -> PathBuf {
    #[cfg(windows)]
    {
        for key in ["SystemRoot", "windir"] {
            if let Some(root) = std::env::var_os(key) {
                let candidate = PathBuf::from(root)
                    .join("System32")
                    .join("OpenSSH")
                    .join("ssh.exe");
                if candidate.is_file() {
                    return candidate;
                }
            }
        }
        PathBuf::from("ssh.exe")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("ssh")
    }
}

#[cfg(not(target_os = "android"))]
fn build_ssh_command() -> Command {
    let cmd = Command::new(ssh_executable());
    #[cfg(windows)]
    let cmd = {
        use std::os::windows::process::CommandExt;
        let mut c = cmd;
        c.creation_flags(0x0800_0000);
        c
    };
    cmd
}

#[cfg(not(target_os = "android"))]
fn ssh_base_args(target: &ParsedTarget) -> Vec<String> {
    let mut args = vec![
        "-T".to_owned(),
        "-o".to_owned(),
        "ConnectTimeout=10".to_owned(),
        "-o".to_owned(),
        "ServerAliveInterval=15".to_owned(),
        "-o".to_owned(),
        "ServerAliveCountMax=3".to_owned(),
        "-o".to_owned(),
        "RemoteCommand=none".to_owned(),
        "-o".to_owned(),
        "RequestTTY=no".to_owned(),
        "-o".to_owned(),
        "PermitLocalCommand=no".to_owned(),
    ];
    args.extend(target.args.iter().cloned());
    args
}

#[cfg(not(target_os = "android"))]
async fn resolve_ssh_destination(target: &ParsedTarget) -> Option<String> {
    let mut args = ssh_base_args(target);
    args.push("-G".to_owned());
    args.push(target.host.clone());

    let mut cmd = build_ssh_command();
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let output = tokio::time::timeout(Duration::from_secs(5), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let mut user = String::new();
    let mut hostname = None;
    let mut port = "22".to_owned();

    for line in text.lines() {
        if let Some((key, value)) = line.split_once(' ') {
            match key {
                "user" => value.trim().clone_into(&mut user),
                "hostname" => hostname = Some(value.trim().to_owned()),
                "port" => value.trim().clone_into(&mut port),
                _ => {}
            }
        }
    }

    let host = hostname?;
    Some(format!("{user}@{host}:{port}"))
}

#[cfg(not(target_os = "android"))]
enum DiscoverOutcome {
    Ready(RemoteAddress),
    NeedsInstallOrUpgrade {
        platform: String,
        target_version: String,
    },
}

#[cfg(not(target_os = "android"))]
async fn discover_or_upgrade_remote_service(
    target: &ParsedTarget,
    askpass_env: &[(String, String)],
    replace: bool,
    target_version: Option<&str>,
) -> Result<RemoteAddress, SshAttemptFailure> {
    match discover_remote_service(target, askpass_env, replace, target_version).await? {
        DiscoverOutcome::Ready(addr) => Ok(addr),
        DiscoverOutcome::NeedsInstallOrUpgrade {
            platform,
            target_version: install_ver,
        } => {
            info!(
                host = %target.host,
                platform = %platform,
                version = %install_ver,
                "installing/upgrading remote Pigu CLI over SSH"
            );
            install_or_upgrade_remote_cli(target, askpass_env, &platform, &install_ver).await?;
            match discover_remote_service(target, askpass_env, true, None).await? {
                DiscoverOutcome::Ready(addr) => {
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
                DiscoverOutcome::NeedsInstallOrUpgrade { .. } => Err(SshAttemptFailure::new(
                    SshErrorCode::Install,
                    "Remote Pigu CLI still unavailable after upgrade",
                )),
            }
        }
    }
}

#[cfg(not(target_os = "android"))]
async fn discover_remote_service(
    target: &ParsedTarget,
    askpass_env: &[(String, String)],
    replace: bool,
    target_version: Option<&str>,
) -> Result<DiscoverOutcome, SshAttemptFailure> {
    let script = build_discover_script(replace, target_version);
    let mut args = ssh_base_args(target);
    args.push(target.host.clone());
    args.push("sh -s".to_owned());

    let mut cmd = build_ssh_command();
    cmd.args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (k, v) in askpass_env {
        cmd.env(k, v);
    }

    let mut child = cmd.spawn().map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            SshAttemptFailure::new(SshErrorCode::SshMissing, err.to_string())
        } else {
            SshAttemptFailure::new(SshErrorCode::Connection, err.to_string())
        }
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(script.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }

    let output = tokio::time::timeout(DISCOVER_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| {
            SshAttemptFailure::new(
                SshErrorCode::Connection,
                "Timed out connecting to SSH host during remote discovery",
            )
        })?
        .map_err(|err| SshAttemptFailure::new(SshErrorCode::Connection, err.to_string()))?;

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

    if !output.status.success() {
        let detail = sanitize_failure_detail(output.status.code(), &stdout, &stderr);
        let code = classify_ssh_stderr(&detail);
        return Err(SshAttemptFailure::new(code, detail));
    }

    let cli_missing = stdout
        .lines()
        .any(|line| line.trim() == "OPENCODE_SSH_CLI_MISSING=1");
    let version_outdated = stdout
        .lines()
        .any(|line| line.trim() == "OPENCODE_SSH_VERSION_OUTDATED=1");
    if cli_missing || version_outdated {
        let platform = parse_remote_platform(&stdout);
        let install_ver = target_version
            .and_then(clean_release_semver)
            .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned());
        return Ok(DiscoverOutcome::NeedsInstallOrUpgrade {
            platform,
            target_version: install_ver,
        });
    }

    let reg = parse_registration(&stdout).ok_or_else(|| {
        SshAttemptFailure::new(
            SshErrorCode::Service,
            "Remote Pigu service did not report an active registration",
        )
    })?;

    Ok(DiscoverOutcome::Ready(parse_connection_address(&reg)?))
}

#[cfg(not(target_os = "android"))]
async fn install_or_upgrade_remote_cli(
    target: &ParsedTarget,
    askpass_env: &[(String, String)],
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

    // Path A: Try direct remote download on the SSH server (fast when the server has GitHub access).
    let remote_script = build_remote_direct_install_script(&release_url);
    if run_remote_shell_script(
        target,
        askpass_env,
        &remote_script,
        None,
        REMOTE_INSTALL_TIMEOUT,
    )
    .await
    .is_ok()
    {
        return Ok(());
    }

    // Path B: Fallback — download the release archive on the local desktop (honoring local proxy/VPN
    // and caching under `~/.pigu/cache/`) and stream it over SSH stdin into the remote host.
    info!(
        host = %target.host,
        platform = %platform,
        version = %clean_ver,
        "direct remote GitHub download failed; falling back to local download + SSH stdin upload"
    );
    let archive_bytes = load_or_download_release_archive(platform, &clean_ver, &release_url)
        .await
        .map_err(|detail| SshAttemptFailure::new(SshErrorCode::Install, detail))?;

    let stdin_install_script = build_remote_stdin_install_script();
    run_remote_shell_script(
        target,
        askpass_env,
        &stdin_install_script,
        Some(&archive_bytes),
        REMOTE_INSTALL_TIMEOUT,
    )
    .await
    .map(|_| ())
    .map_err(|detail| SshAttemptFailure::new(SshErrorCode::Install, detail))
}

#[cfg(not(target_os = "android"))]
async fn run_remote_shell_script(
    target: &ParsedTarget,
    askpass_env: &[(String, String)],
    script: &str,
    stdin_payload: Option<&[u8]>,
    timeout: Duration,
) -> Result<String, String> {
    let mut args = ssh_base_args(target);
    args.push(target.host.clone());
    if stdin_payload.is_some() {
        args.push(format!("sh -c {}", shell_single_quote(script)));
    } else {
        args.push("sh -s".to_owned());
    }

    let mut cmd = build_ssh_command();
    cmd.args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (k, v) in askpass_env {
        cmd.env(k, v);
    }

    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        let bytes = stdin_payload.unwrap_or(script.as_bytes());
        stdin
            .write_all(bytes)
            .await
            .map_err(|e| format!("failed streaming payload to remote SSH host: {e}"))?;
        let _ = stdin.shutdown().await;
    }

    let output = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .map_err(|_| "Timed out upgrading remote Pigu CLI over SSH".to_owned())?
        .map_err(|e| e.to_string())?;

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.status.success() {
        return Err(sanitize_failure_detail(
            output.status.code(),
            &stdout,
            &stderr,
        ));
    }
    Ok(stdout)
}

pub(crate) async fn load_or_download_release_archive(
    platform: &str,
    version: &str,
    url: &str,
) -> Result<Vec<u8>, String> {
    let cache_dir = crate::resolve_user_home_dir().map(|h| h.join(".pigu").join("cache"));
    let cache_file = cache_dir
        .as_ref()
        .map(|d| d.join(format!("pigu-v{version}-{platform}.tar.gz")));

    if let Some(ref cached) = cache_file
        && let Ok(bytes) = std::fs::read(cached)
        && bytes.len() >= MIN_RELEASE_ARCHIVE_BYTES
    {
        return Ok(bytes);
    }

    let dl_timeout = Duration::from_secs(180);
    #[cfg(not(target_os = "android"))]
    let resp = {
        let proxy = crate::updater::detect_system_http_proxy().await;
        if let Some(proxy_url) = proxy.as_deref()
            && let Some(proxied) = crate::updater::build_http_client(Some(proxy_url), dl_timeout)
            && let Ok(r) = proxied.get(url).send().await
            && r.status().is_success()
        {
            r
        } else {
            let direct = crate::updater::build_http_client(None, dl_timeout)
                .ok_or_else(|| "failed creating direct HTTP client".to_owned())?;
            let r = direct
                .get(url)
                .send()
                .await
                .map_err(|e| format!("failed downloading {url}: {e}"))?;
            if !r.status().is_success() {
                return Err(format!("failed downloading {url}: HTTP {}", r.status()));
            }
            r
        }
    };
    #[cfg(target_os = "android")]
    let resp = {
        let client = reqwest::Client::builder()
            .timeout(dl_timeout)
            .user_agent(format!("PiguDesktop/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("failed creating HTTP client: {e}"))?;
        let r = client
            .get(url)
            .send()
            .await
            .map_err(|e| format!("failed downloading {url}: {e}"))?;
        if !r.status().is_success() {
            return Err(format!("failed downloading {url}: HTTP {}", r.status()));
        }
        r
    };
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("failed reading archive bytes from {url}: {e}"))?
        .to_vec();
    if bytes.len() < MIN_RELEASE_ARCHIVE_BYTES {
        return Err(format!(
            "downloaded archive from {url} looks truncated ({} bytes)",
            bytes.len()
        ));
    }

    if let (Some(dir), Some(dest)) = (cache_dir, cache_file)
        && std::fs::create_dir_all(&dir).is_ok()
    {
        let tmp = dir.join(format!(
            ".pigu-v{version}-{platform}.{}.tmp",
            std::process::id()
        ));
        if std::fs::write(&tmp, &bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &dest);
            let _ = std::fs::remove_file(&tmp);
        }
    }

    Ok(bytes)
}

pub(crate) fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub(crate) fn parse_remote_platform(output: &str) -> String {
    let raw_os = output
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("OPENCODE_SSH_REMOTE_OS="))
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let raw_arch = output
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("OPENCODE_SSH_REMOTE_ARCH="))
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let os = if raw_os.starts_with("darwin") {
        "darwin"
    } else {
        "linux"
    };
    let arch = if raw_arch == "aarch64" || raw_arch == "arm64" {
        "arm64"
    } else {
        "x64"
    };
    format!("{os}-{arch}")
}

const REMOTE_EXTRACT_AND_INSTALL_TAIL: &str = r#"tar -xzf "$stage/pigu.tar.gz" -C "$stage"
bin_src=""
for cand in \
  "$stage/pigu" \
  "$stage/bin/pigu" \
  "$stage/Pigu.app/Contents/Resources/pigu" \
  "$stage/bin/opencode" \
  "$stage/opencode" \
  "$stage/package/bin/pigu" \
  "$stage/package/bin/opencode"; do
  if [ -f "$cand" ]; then
    bin_src="$cand"
    break
  fi
done
if [ -z "$bin_src" ]; then
  echo "Could not locate pigu binary in downloaded release archive" >&2
  exit 1
fi
mkdir -p "$HOME/.pigu/libexec" "$HOME/.pigu/bin" "$HOME/.local/bin" "$HOME/.opencode/bin"
stage_bin="$HOME/.pigu/libexec/.pigu-bin.tmp.$$"
cp -fL "$bin_src" "$stage_bin"
chmod 755 "$stage_bin"
mv -f "$stage_bin" "$HOME/.pigu/libexec/pigu-bin"
cat > "$HOME/.pigu/bin/pigu" <<'PIGU_WRAPPER_EOF'
#!/usr/bin/env bash
if [ "${1:-}" != "run" ]; then
  export OPENCODE_DB="${OPENCODE_DB:-opencode-local.db}"
  export OPENCODE_CONFIG_DIR="${OPENCODE_CONFIG_DIR:-$HOME/.config/pigu}"
fi
exec "$HOME/.pigu/libexec/pigu-bin" "$@"
PIGU_WRAPPER_EOF
chmod 755 "$HOME/.pigu/bin/pigu"
for shim in "$HOME/.local/bin/pigu" "$HOME/.opencode/bin/pigu" "$HOME/.opencode/bin/opencode"; do
  rm -f "$shim"
  cp "$HOME/.pigu/bin/pigu" "$shim"
  chmod 755 "$shim"
done
if [ -w "/usr/local/bin" ]; then
  for sys_shim in "/usr/local/bin/pigu" "/usr/local/bin/opencode"; do
    rm -f "$sys_shim" 2>/dev/null || true
    cp "$HOME/.pigu/bin/pigu" "$sys_shim" 2>/dev/null || true
    chmod 755 "$sys_shim" 2>/dev/null || true
  done
fi
"#;

pub(crate) fn build_remote_direct_install_script(url: &str) -> String {
    let quoted_url = shell_single_quote(url);
    format!(
        r#"set -eu
if [ -f /etc/network_turbo ] && [ -z "${{http_proxy:-}}" ]; then
  . /etc/network_turbo >/dev/null 2>&1 || true
fi
mkdir -p "$HOME/.pigu"
stage=$(mktemp -d "$HOME/.pigu/.install-XXXXXX")
trap 'rm -rf "$stage"' EXIT
if command -v curl >/dev/null 2>&1; then
  curl -fsSL --connect-timeout 15 --max-time 180 {quoted_url} -o "$stage/pigu.tar.gz"
elif command -v wget >/dev/null 2>&1; then
  wget -T 180 -O "$stage/pigu.tar.gz" {quoted_url}
else
  echo "Neither curl nor wget found on remote host" >&2
  exit 1
fi
{REMOTE_EXTRACT_AND_INSTALL_TAIL}"#
    )
}

pub(crate) fn build_remote_stdin_install_script() -> String {
    format!(
        r#"set -eu
mkdir -p "$HOME/.pigu"
stage=$(mktemp -d "$HOME/.pigu/.install-XXXXXX")
trap 'rm -rf "$stage"' EXIT
cat > "$stage/pigu.tar.gz"
{REMOTE_EXTRACT_AND_INSTALL_TAIL}"#
    )
}

#[cfg(not(target_os = "android"))]
fn spawn_tunnel(
    target: &ParsedTarget,
    local_port: u16,
    remote: &RemoteAddress,
    askpass_env: &[(String, String)],
) -> Result<Child, SshAttemptFailure> {
    // OpenSSH uses the first-obtained option value, so placing `ControlMaster=no` and
    // `ControlPersist=no` ahead of `target.args` on Unix makes this tunnel attach as a
    // lightweight slave over the already-authenticated `ControlPath` socket without a second
    // handshake. Windows OpenSSH does not support Unix ControlMaster sockets.
    let mut args = if cfg!(unix) {
        vec![
            "-o".to_owned(),
            "ControlMaster=no".to_owned(),
            "-o".to_owned(),
            "ControlPersist=no".to_owned(),
        ]
    } else {
        Vec::new()
    };
    args.extend(ssh_base_args(target));
    args.extend([
        "-o".to_owned(),
        "ExitOnForwardFailure=yes".to_owned(),
        "-L".to_owned(),
        format!("127.0.0.1:{local_port}:{}:{}", remote.host, remote.port),
        target.host.clone(),
        "sh -c 'exec cat >/dev/null'".to_owned(),
    ]);

    let mut cmd = build_ssh_command();
    cmd.args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (k, v) in askpass_env {
        cmd.env(k, v);
    }

    cmd.spawn().map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            SshAttemptFailure::new(SshErrorCode::SshMissing, err.to_string())
        } else {
            SshAttemptFailure::new(SshErrorCode::Connection, err.to_string())
        }
    })
}

pub(crate) fn build_discover_script(replace: bool, target_version: Option<&str>) -> String {
    let replace_flag = if replace { "1" } else { "0" };
    let clean_target = target_version.and_then(clean_release_semver);
    // Fast path (replace == false and no target_version upgrade requested): inspect existing
    // service registration files and verify BOTH the daemon PID AND version parity against the
    // installed CLI binary so a stale legacy `opencode/service.json` (e.g. v1.1.0) can never
    // hijack a newer installed `pigu` binary.
    let fast_path = if replace || clean_target.is_some() {
        ""
    } else {
        r#"cli_ver_fast=$("$cli" --version 2>/dev/null | head -n 1 | awk '{for(i=1;i<=NF;i++){v=$i; sub(/^[vV]/,"",v); if(v ~ /^[0-9]+\.[0-9]+\.[0-9]+/){sub(/[^0-9.].*$/,"",v); print v; exit}}}' || true)
for file in "${XDG_STATE_HOME:-$HOME/.local/state}"/pigu/service*.json "${XDG_STATE_HOME:-$HOME/.local/state}"/opencode/service*.json; do
  if [ ! -f "$file" ]; then continue; fi
  reg_pid=$(sed -n 's/.*"pid"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$file" 2>/dev/null | head -n 1 || true)
  reg_url=$(sed -n 's/.*"url"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$file" 2>/dev/null | head -n 1 || true)
  reg_ver=$(sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$file" 2>/dev/null | head -n 1 || true)
  if [ -n "$cli_ver_fast" ] && [ -n "$reg_ver" ] && [ "$reg_ver" != "$cli_ver_fast" ]; then
    continue
  fi
  if [ -n "$reg_pid" ] && [ -n "$reg_url" ] && kill -0 "$reg_pid" 2>/dev/null; then
    if [ -r "/proc/$reg_pid/cmdline" ] && tr '\0' ' ' < "/proc/$reg_pid/cmdline" 2>/dev/null | grep -qiE 'pigu|opencode|bun'; then
      printf 'OPENCODE_SSH_STATUS=%s\n' "$reg_url"
      printf 'OPENCODE_SSH_REGISTRATION_BEGIN\n'
      cat "$file"
      printf '\nOPENCODE_SSH_REGISTRATION_END\n'
      exit 0
    fi
  fi
done
"#
    };
    let version_check = if let Some(ref req_ver) = clean_target {
        let mut parts = req_ver.split('.');
        let req_maj = parts.next().unwrap_or("0");
        let req_min = parts.next().unwrap_or("0");
        let req_pat = parts.next().unwrap_or("0");
        format!(
            r#"remote_ver=$("$cli" --version 2>/dev/null | head -n 1 | awk '{{for(i=1;i<=NF;i++){{v=$i; sub(/^[vV]/,"",v); if(v ~ /^[0-9]+\.[0-9]+\.[0-9]+/){{sub(/[^0-9.].*$/,"",v); print v; exit}}}}}}' || true)
ver_outdated=1
if [ -n "$remote_ver" ]; then
  ver_outdated=$(awk -v r="$remote_ver" -v tmaj="{req_maj}" -v tmin="{req_min}" -v tpat="{req_pat}" 'BEGIN {{
    split(r, a, ".");
    rmaj = a[1] + 0; rmin = a[2] + 0; rpat = a[3] + 0;
    if (rmaj > tmaj || (rmaj == tmaj && (rmin > tmin || (rmin == tmin && rpat >= tpat)))) print "0"; else print "1";
  }}')
fi
if [ "$ver_outdated" = "1" ]; then
  printf 'OPENCODE_SSH_REMOTE_OS=%s\n' "$(uname -s | tr '[:upper:]' '[:lower:]')"
  printf 'OPENCODE_SSH_REMOTE_ARCH=%s\n' "$(uname -m)"
  printf 'OPENCODE_SSH_REMOTE_VERSION=%s\n' "$remote_ver"
  printf 'OPENCODE_SSH_VERSION_OUTDATED=1\n'
  exit 0
fi
"#
        )
    } else {
        String::new()
    };
    format!(
        r#"set -eu
cli=$(command -v pigu || command -v opencode || true)
if [ -z "$cli" ] && [ -x "$HOME/.pigu/bin/pigu" ]; then cli="$HOME/.pigu/bin/pigu"; fi
if [ -z "$cli" ] && [ -x "$HOME/.local/bin/pigu" ]; then cli="$HOME/.local/bin/pigu"; fi
if [ -z "$cli" ] && [ -x "$HOME/.opencode/bin/pigu" ]; then cli="$HOME/.opencode/bin/pigu"; fi
if [ -z "$cli" ] && [ -x "$HOME/.opencode/bin/opencode" ]; then cli="$HOME/.opencode/bin/opencode"; fi
if [ -z "$cli" ]; then
  for binary in "$HOME"/.opencode/desktop-ssh/0.0.0-beta-*/pigu "$HOME"/.opencode/desktop-ssh/0.0.0-beta-*/opencode; do
    if [ -x "$binary" ]; then cli="$binary"; fi
  done
fi
if [ -z "$cli" ]; then
  printf 'OPENCODE_SSH_REMOTE_OS=%s\n' "$(uname -s | tr '[:upper:]' '[:lower:]')"
  printf 'OPENCODE_SSH_REMOTE_ARCH=%s\n' "$(uname -m)"
  printf 'OPENCODE_SSH_CLI_MISSING=1\n'
  exit 0
fi
{fast_path}{version_check}status=$("$cli" service status 2>/dev/null || printf 'stopped\n')
if [ "$status" = stopped ]; then
  "$cli" service start
  status=$("$cli" service status 2>/dev/null || printf 'stopped\n')
elif [ "{replace_flag}" = 1 ]; then
  "$cli" service restart
  status=$("$cli" service status 2>/dev/null || printf 'stopped\n')
else
  cli_ver_now=$("$cli" --version 2>/dev/null | head -n 1 | awk '{{for(i=1;i<=NF;i++){{v=$i; sub(/^[vV]/,"",v); if(v ~ /^[0-9]+\.[0-9]+\.[0-9]+/){{sub(/[^0-9.].*$/,"",v); print v; exit}}}}}}' || true)
  if [ -n "$cli_ver_now" ]; then
    for reg_file in "${{XDG_STATE_HOME:-$HOME/.local/state}}"/pigu/service*.json "${{XDG_STATE_HOME:-$HOME/.local/state}}"/opencode/service*.json; do
      if [ ! -f "$reg_file" ] || ! grep -qF "$status" "$reg_file" 2>/dev/null; then continue; fi
      reg_ver=$(sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$reg_file" | head -n 1 || true)
      if [ -n "$reg_ver" ] && [ "$reg_ver" != "$cli_ver_now" ]; then
        "$cli" service restart
        status=$("$cli" service status 2>/dev/null || printf 'stopped\n')
        break
      fi
    done
  fi
fi
if [ "$status" = stopped ]; then exit 0; fi
printf 'OPENCODE_SSH_STATUS=%s\n' "$status"
for file in "${{XDG_STATE_HOME:-$HOME/.local/state}}"/pigu/service*.json "${{XDG_STATE_HOME:-$HOME/.local/state}}"/opencode/service*.json; do
  if [ ! -f "$file" ]; then continue; fi
  printf 'OPENCODE_SSH_REGISTRATION_BEGIN\n'
  cat "$file"
  printf '\nOPENCODE_SSH_REGISTRATION_END\n'
done
"#
    )
}

pub(crate) async fn wait_until_ready(
    tunnel_port: u16,
    http: &SshHttp,
    inner: &Arc<Mutex<SshInner>>,
    id: &str,
    attempt: u64,
) -> bool {
    let mut deadline = Instant::now() + HEALTH_WAIT_TIMEOUT;
    loop {
        if is_authenticating(inner, id, attempt) {
            deadline = Instant::now() + HEALTH_WAIT_TIMEOUT;
        }
        if Instant::now() >= deadline {
            return false;
        }
        // Wait for OpenSSH's `-L` listener to bind before issuing HTTP probes through the proxy.
        if tokio::net::TcpStream::connect(("127.0.0.1", tunnel_port))
            .await
            .is_ok()
            && check_health(http).await
        {
            return true;
        }
        tokio::time::sleep(HEALTH_POLL_INTERVAL).await;
    }
}

fn is_authenticating(inner: &Arc<Mutex<SshInner>>, id: &str, attempt: u64) -> bool {
    inner.lock().is_ok_and(|guard| {
        guard.servers.get(id).is_some_and(|entry| {
            entry.active_attempt == Some(attempt) && entry.stage == SshStage::Authentication
        })
    })
}

async fn check_health(http: &SshHttp) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
    else {
        return false;
    };
    let auth = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("opencode:{}", http.password))
    );
    let url = format!("{}/api/info", http.url.trim_end_matches('/'));
    client
        .get(url)
        .header("authorization", auth)
        .send()
        .await
        .is_ok_and(|resp| resp.status().is_success())
}

async fn probe_health_version(http: &SshHttp) -> Option<String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(2500))
        .build()
        .ok()?;
    let auth = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("opencode:{}", http.password))
    );
    let url = format!("{}/api/info", http.url.trim_end_matches('/'));
    let resp = client
        .get(url)
        .header("authorization", auth)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    body.get("version")
        .and_then(Value::as_str)
        .and_then(clean_release_semver)
}

async fn probe_latest_github_release() -> Option<String> {
    let timeout = Duration::from_secs(6);
    let url = "https://github.com/AntarcticLu/pigu/releases/latest";
    #[cfg(not(target_os = "android"))]
    let resp = {
        let proxy = crate::updater::detect_system_http_proxy().await;
        if let Some(proxy_url) = proxy.as_deref()
            && let Some(proxied) = crate::updater::build_http_client(Some(proxy_url), timeout)
            && let Ok(r) = proxied.head(url).send().await
            && r.status().is_success()
        {
            r
        } else {
            let direct = crate::updater::build_http_client(None, timeout)?;
            let r = direct.head(url).send().await.ok()?;
            if !r.status().is_success() {
                return None;
            }
            r
        }
    };
    #[cfg(target_os = "android")]
    let resp = {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .user_agent(format!("PiguDesktop/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .ok()?;
        let r = client.head(url).send().await.ok()?;
        if !r.status().is_success() {
            return None;
        }
        r
    };
    let final_url = resp.url().as_str();
    let (_, tag_tail) = final_url.rsplit_once("/releases/tag/")?;
    let tag = tag_tail.split(['/', '?', '#']).next().unwrap_or_default();
    clean_release_semver(tag)
}

#[cfg(not(target_os = "android"))]
async fn cleanup_control_master(
    control_path: Option<&std::path::Path>,
    control_dir: Option<&std::path::Path>,
    host: &str,
) {
    #[cfg(unix)]
    if let Some(ctrl) = control_path {
        let mut cmd = Command::new(ssh_executable());
        cmd.args([
            "-o",
            &format!("ControlPath={}", ctrl.display()),
            "-O",
            "exit",
            host,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
        let _ = tokio::time::timeout(Duration::from_millis(1500), cmd.status()).await;
    }
    #[cfg(not(unix))]
    let _ = (control_path, host);

    if let Some(dir) = control_dir {
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(not(target_os = "android"))]
fn create_control_dir() -> Option<PathBuf> {
    let short_id = &Uuid::new_v4().simple().to_string()[..12];
    #[cfg(unix)]
    let base = PathBuf::from("/tmp");
    #[cfg(not(unix))]
    let base = std::env::temp_dir();

    let dir = base.join(format!("pigu-ssh-{short_id}"));
    if std::fs::create_dir_all(&dir).is_err() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    Some(dir)
}

#[cfg(not(target_os = "android"))]
fn allocate_free_loopback_port() -> Option<u16> {
    let listener = StdTcpListener::bind(("127.0.0.1", 0)).ok()?;
    Some(listener.local_addr().ok()?.port())
}

// ---- Storage Persistence & Electron Migration ----

fn load_or_import_saved_servers(storage: &DesktopStorage) -> Vec<SshConfig> {
    if let Ok(snap) = storage.items(STORAGE_NAMESPACE)
        && let Some(raw) = snap.items.get(STORAGE_KEY_SERVERS)
        && let Ok(parsed) = serde_json::from_str::<Vec<SshConfig>>(raw)
        && !parsed.is_empty()
    {
        debug!(
            count = parsed.len(),
            "loaded saved SSH servers from Tauri storage"
        );
        return parsed;
    }

    if let Some(raw) =
        DesktopStorage::read_legacy_electron_state(STORAGE_NAMESPACE, STORAGE_KEY_SERVERS)
        && let Ok(parsed) = serde_json::from_str::<Vec<SshConfig>>(&raw)
        && !parsed.is_empty()
    {
        info!(
            count = parsed.len(),
            "imported saved SSH servers from Electron Pigu storage"
        );
        persist_saved_servers(storage, &parsed);
        return parsed;
    }

    Vec::new()
}

fn persist_saved_servers(storage: &DesktopStorage, configs: &[SshConfig]) {
    let Ok(encoded) = serde_json::to_string(configs) else {
        return;
    };
    let mut insert = HashMap::new();
    insert.insert(STORAGE_KEY_SERVERS.to_owned(), encoded);
    if let Err(err) = storage.update(STORAGE_NAMESPACE, &insert, &[]) {
        warn!("failed persisting saved SSH servers: {err}");
    }
}

fn emit_state(app: &AppHandle, state: &SshStatePayload) {
    let payload = json!({
        "_tag": "PluginState",
        "ipc": "ssh",
        "state": state,
    });
    if let Err(err) = app.emit_to("main", "desktop-event", payload) {
        warn!("failed emitting ssh PluginState event: {err}");
    }
}

// ---- Parsing & Validation Helpers ----

pub(crate) fn parse_target(input: &str) -> Result<ParsedTarget, SshAttemptFailure> {
    let mut tokens = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];
        if c == '\n' || c == '\r' || c == '\0' {
            return Err(SshAttemptFailure::new(SshErrorCode::Input, ""));
        }

        if c == '\\'
            && quote != Some('\'')
            && i + 1 < chars.len()
            && (chars[i + 1].is_whitespace() || matches!(chars[i + 1], '\\' | '"' | '\''))
        {
            i += 1;
            word.push(chars[i]);
            started = true;
            i += 1;
            continue;
        }

        if let Some(active_quote) = quote {
            if c == active_quote {
                quote = None;
            } else {
                word.push(c);
            }
            i += 1;
            continue;
        }

        if c == '\'' || c == '"' {
            quote = Some(c);
            started = true;
            i += 1;
            continue;
        }

        if c.is_whitespace() {
            if started {
                tokens.push(std::mem::take(&mut word));
                started = false;
            }
            i += 1;
            continue;
        }

        word.push(c);
        started = true;
        i += 1;
    }

    if quote.is_some() {
        return Err(SshAttemptFailure::new(SshErrorCode::Input, ""));
    }
    if started {
        tokens.push(word);
    }

    let mut idx = 0;
    if tokens.first().map(String::as_str) == Some("ssh") {
        idx += 1;
    }

    let allowed_options: HashSet<&str> = HashSet::from([
        "hostname",
        "user",
        "port",
        "identityfile",
        "identityagent",
        "identitiesonly",
        "proxyjump",
        "proxycommand",
        "connecttimeout",
        "addressfamily",
    ]);

    let mut args = Vec::new();
    while idx < tokens.len() && tokens[idx].starts_with('-') {
        let token = &tokens[idx];
        idx += 1;

        if matches!(token.as_str(), "-4" | "-6" | "-C" | "-A" | "-a") {
            args.push(token.clone());
            continue;
        }

        if token.len() < 2 {
            return Err(SshAttemptFailure::new(SshErrorCode::Input, ""));
        }
        let flag = &token[..2];
        if !matches!(flag, "-p" | "-l" | "-i" | "-F" | "-J" | "-o") {
            return Err(SshAttemptFailure::new(SshErrorCode::Input, ""));
        }

        let value = if token.len() > 2 {
            token[2..].to_owned()
        } else if idx < tokens.len() {
            let next = tokens[idx].clone();
            idx += 1;
            next
        } else {
            return Err(SshAttemptFailure::new(SshErrorCode::Input, ""));
        };

        if value.is_empty() || value.starts_with('-') {
            return Err(SshAttemptFailure::new(SshErrorCode::Input, ""));
        }

        if flag == "-p" {
            let port_num = value
                .parse::<u16>()
                .map_err(|_| SshAttemptFailure::new(SshErrorCode::Input, ""))?;
            if port_num == 0 {
                return Err(SshAttemptFailure::new(SshErrorCode::Input, ""));
            }
        }

        if flag == "-o" {
            let opt_key = value
                .split(['=', ' ', '\t'])
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if !allowed_options.contains(opt_key.as_str()) {
                return Err(SshAttemptFailure::new(SshErrorCode::Input, ""));
            }
        }

        args.push(flag.to_owned());
        args.push(value);
    }

    if idx + 1 != tokens.len() {
        return Err(SshAttemptFailure::new(SshErrorCode::Input, ""));
    }
    let host = tokens[idx].clone();
    if host.is_empty()
        || host.starts_with('-')
        || !host.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '_' | '@' | '.' | ':' | '[' | ']' | '%' | '-')
        })
    {
        return Err(SshAttemptFailure::new(SshErrorCode::Input, ""));
    }

    if let Some((user_part, _)) = host.rsplit_once('@')
        && user_part.contains(':')
    {
        return Err(SshAttemptFailure::new(SshErrorCode::Input, ""));
    }

    Ok(ParsedTarget { host, args })
}

pub(crate) fn parse_registration(output: &str) -> Option<RemoteRegistration> {
    let status = output
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("OPENCODE_SSH_STATUS="))
        .map(str::trim)?;

    if status.is_empty() {
        return None;
    }

    let mut rest = output;
    while let Some(begin_idx) = rest.find("OPENCODE_SSH_REGISTRATION_BEGIN") {
        let after_begin = &rest[begin_idx + "OPENCODE_SSH_REGISTRATION_BEGIN".len()..];
        let Some(end_idx) = after_begin.find("OPENCODE_SSH_REGISTRATION_END") else {
            break;
        };
        let body = after_begin[..end_idx].trim();
        if let Ok(reg) = serde_json::from_str::<RemoteRegistration>(body)
            && reg.url == status
            && reg.pid > 0
        {
            return Some(reg);
        }
        rest = &after_begin[end_idx + "OPENCODE_SSH_REGISTRATION_END".len()..];
    }

    None
}

pub(crate) fn parse_connection_address(
    reg: &RemoteRegistration,
) -> Result<RemoteAddress, SshAttemptFailure> {
    let parsed = Url::parse(&reg.url)
        .map_err(|_| SshAttemptFailure::new(SshErrorCode::Service, "invalid remote service URL"))?;
    if parsed.scheme() != "http" {
        return Err(SshAttemptFailure::new(
            SshErrorCode::Service,
            "remote service URL must use http",
        ));
    }
    let host_str = parsed.host_str().unwrap_or_default();
    let normalized_host = match host_str {
        "127.0.0.1" | "localhost" | "0.0.0.0" | "[::]" => "127.0.0.1".to_owned(),
        "[::1]" => "[::1]".to_owned(),
        _ => {
            return Err(SshAttemptFailure::new(
                SshErrorCode::Service,
                format!("remote service host `{host_str}` is not loopback"),
            ));
        }
    };
    let port = parsed.port().unwrap_or(80);
    Ok(RemoteAddress {
        host: normalized_host,
        port,
        password: reg.password.clone(),
        version: reg.version.clone(),
    })
}

pub(crate) fn sanitize_failure_detail(code: Option<i32>, stdout: &str, stderr: &str) -> String {
    let mut cleaned_stdout = stdout.to_owned();
    while let Some(start) = cleaned_stdout.find("OPENCODE_SSH_REGISTRATION_BEGIN") {
        if let Some(end_rel) = cleaned_stdout[start..].find("OPENCODE_SSH_REGISTRATION_END") {
            let end = start + end_rel + "OPENCODE_SSH_REGISTRATION_END".len();
            cleaned_stdout.replace_range(start..end, "");
        } else {
            cleaned_stdout.truncate(start);
            break;
        }
    }

    let parts: Vec<&str> = [stderr.trim(), cleaned_stdout.trim()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect();

    if parts.is_empty() {
        format!(
            "{{\"exitCode\":{}}}",
            code.map_or_else(|| "null".into(), |c| c.to_string())
        )
    } else {
        parts.join("\n")
    }
}

#[cfg(not(target_os = "android"))]
fn classify_ssh_stderr(detail: &str) -> SshErrorCode {
    let lower = detail.to_ascii_lowercase();
    if lower.contains("host key verification failed")
        || lower.contains("remote host identification has changed")
    {
        return SshErrorCode::HostKey;
    }
    SshErrorCode::Connection
}

pub(crate) fn clean_release_semver(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('v').trim_start_matches('V');
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(format!("{major}.{minor}.{patch}"))
}

pub(crate) fn compare_semver(a: &str, b: &str) -> std::cmp::Ordering {
    let parse = |s: &str| -> (u64, u64, u64) {
        let mut iter = s.split('.').map(|p| p.parse::<u64>().unwrap_or(0));
        (
            iter.next().unwrap_or(0),
            iter.next().unwrap_or(0),
            iter.next().unwrap_or(0),
        )
    };
    parse(a).cmp(&parse(b))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn parse_target_supports_ssh_prefix_and_flags() {
        let parsed = parse_target("ssh lsy@216.18.202.194").unwrap();
        assert_eq!(parsed.host, "lsy@216.18.202.194");
        assert_eq!(parsed.args, Vec::<String>::new());

        let with_flags = parse_target(
            "ssh -p 2222 -i '/Users/a b/id_ed25519' -o ProxyJump=bastion user@10.0.0.5",
        )
        .unwrap();
        assert_eq!(with_flags.host, "user@10.0.0.5");
        assert_eq!(
            with_flags.args,
            vec![
                "-p",
                "2222",
                "-i",
                "/Users/a b/id_ed25519",
                "-o",
                "ProxyJump=bastion"
            ]
        );
    }

    #[test]
    fn parse_target_rejects_unsafe_options_and_extra_commands() {
        assert!(parse_target("ssh user@host rm -rf /").is_err());
        assert!(parse_target("ssh -o LocalCommand=whoami user@host").is_err());
        assert!(parse_target("ssh -p 99999 user@host").is_err());
        assert!(parse_target("ssh user:pass@host").is_err());
        assert!(parse_target("ssh \"unterminated").is_err());
    }

    #[test]
    fn parse_registration_matches_active_status_url() {
        let output = r#"
OPENCODE_SSH_STATUS=http://127.0.0.1:41234
OPENCODE_SSH_REGISTRATION_BEGIN
{"url":"http://127.0.0.1:40000","password":"old","version":"1.0.0","pid":12}
OPENCODE_SSH_REGISTRATION_END
OPENCODE_SSH_REGISTRATION_BEGIN
{"url":"http://127.0.0.1:41234","password":"secret-pw","version":"1.1.0","pid":999}
OPENCODE_SSH_REGISTRATION_END
"#;
        let reg = parse_registration(output).unwrap();
        assert_eq!(reg.url, "http://127.0.0.1:41234");
        assert_eq!(reg.password, "secret-pw");
        assert_eq!(reg.version, "1.1.0");
        assert_eq!(reg.pid, 999);

        let addr = parse_connection_address(&reg).unwrap();
        assert_eq!(addr.host, "127.0.0.1");
        assert_eq!(addr.port, 41234);
    }

    #[test]
    fn ssh_state_serializes_matching_contract_schema() {
        let storage = Arc::new(DesktopStorage::open_in_memory().unwrap());
        let mut insert = HashMap::new();
        insert.insert(
            STORAGE_KEY_SERVERS.into(),
            r#"[{"id":"srv-1","target":"ssh lsy@216.18.202.194","name":"pigutoken"}]"#.into(),
        );
        storage.update(STORAGE_NAMESPACE, &insert, &[]).unwrap();

        let host = SshHost::new(storage);
        let snap = host.state_snapshot();
        assert_eq!(snap.revision, 1);
        assert_eq!(snap.servers.len(), 1);
        assert_eq!(snap.servers[0].config.name, "pigutoken");
        assert!(snap.servers[0].saved);
        assert_eq!(snap.servers[0].stage, SshStage::Disconnected);

        let val = serde_json::to_value(&snap).unwrap();
        assert!(val["servers"][0].get("http").is_none());
        assert!(val["servers"][0].get("prompt").is_none());
        assert!(val["servers"][0].get("error").is_none());
        assert_eq!(val["servers"][0]["stage"], "disconnected");
    }

    #[test]
    fn semver_parsing_and_comparison() {
        assert_eq!(clean_release_semver("v1.1.0"), Some("1.1.0".into()));
        assert_eq!(clean_release_semver("1.2.3-beta.1"), Some("1.2.3".into()));
        assert!(compare_semver("1.0.9", "1.1.0").is_lt());
        assert!(compare_semver("1.1.0", "1.1.0").is_eq());
    }

    #[test]
    fn discover_script_emits_version_check_for_target_upgrade() {
        let script = build_discover_script(true, Some("1.2.1"));
        assert!(script.contains("OPENCODE_SSH_VERSION_OUTDATED=1"));
        assert!(script.contains("tmaj=\"1\""));
        assert!(script.contains("tmin=\"2\""));
        assert!(script.contains("tpat=\"1\""));
        assert_eq!(
            parse_remote_platform(
                "OPENCODE_SSH_REMOTE_OS=linux\nOPENCODE_SSH_REMOTE_ARCH=x86_64\n"
            ),
            "linux-x64"
        );
        assert_eq!(
            parse_remote_platform(
                "OPENCODE_SSH_REMOTE_OS=darwin\nOPENCODE_SSH_REMOTE_ARCH=arm64\n"
            ),
            "darwin-arm64"
        );
        let fast = build_discover_script(false, None);
        assert!(fast.contains("cli_ver_fast="));
        assert!(fast.contains("[ \"$reg_ver\" != \"$cli_ver_fast\" ]"));
    }
}
