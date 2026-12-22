//! Native Rust WSL plugin host for Windows desktop (`ipc: "wsl"`).
//!
//! Mirrors `packages/gui-plugins/src/wsl/` (`contract.ts`, `runtime.ts`, `servers.ts`, `sidecar.ts`)
//! without any Electron/Node.js runtime dependency:
//! - Probes WSL availability, installed distros (`wsl.exe --list --verbose`), and online catalog
//!   (`wsl.exe --list --online`), auto-decoding `wsl.exe`'s UTF-16LE and UTF-8 streams.
//! - Probes distro executability (`bash`, `curl`) and installed Pigu/OpenCode CLI version.
//! - Supports elevated WSL runtime install, distro installation, and Pigu CLI installation inside
//!   distros.
//! - Spawns per-distro `pigu`/`opencode serve` sidecars wrapped in an authenticated loopback proxy
//!   so server credentials never cross into `WebView2` and CORS works transparently.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use base64::Engine;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tracing::{debug, info, warn};

use crate::error::{DesktopError, DesktopResult};
use crate::proxy::{LoopbackProxy, ProxyConfig, spawn_loopback_proxy};
use crate::storage::DesktopStorage;

const STORAGE_NAMESPACE: &str = "pigu.wsl.dat";
const STORAGE_SERVERS_KEY: &str = "servers";
const DEFAULT_WSL_TIMEOUT: Duration = Duration::from_secs(20);
const INSTALL_WSL_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const HEALTH_POLL_TIMEOUT: Duration = Duration::from_secs(30);
const PIGU_INSTALLER_URL: &str = "https://raw.githubusercontent.com/AntarcticLu/pigu/dev/install";

/// Saved WSL server config (`WslServerConfig` in `contract.ts`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WslServerConfig {
    /// Stable ID (`wsl:<distro>`).
    pub(crate) id: String,
    /// WSL distribution name (e.g. `Ubuntu-24.04`).
    pub(crate) distro: String,
}

/// Live runtime status of a configured WSL server (`WslServerRuntime` in `contract.ts`).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum WslServerRuntime {
    /// Sidecar is being discovered/started.
    Starting,
    /// Sidecar and its loopback proxy are ready.
    Ready {
        /// Loopback URL safe for the renderer to connect to.
        url: String,
        /// Optional password (always `None` when wrapped behind the loopback auth proxy).
        password: Option<String>,
    },
    /// Startup or running sidecar failed.
    Failed {
        /// Human-readable error message.
        message: String,
    },
    /// Sidecar is stopped.
    Stopped,
}

/// Per-distro active job (`WslDistroJob` in `contract.ts`).
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum WslDistroJob {
    /// Probing distro execution and CLI version.
    Probing,
    /// Installing a WSL distribution.
    Installing,
    /// Installing or updating Pigu/OpenCode CLI inside the distro.
    Updating,
    /// Starting the distro sidecar.
    Starting,
    /// Removing the server entry.
    Removing,
}

/// WSL runtime availability check (`WslRuntimeCheck` in `contract.ts`).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WslRuntimeCheck {
    /// Whether `wsl.exe --version` succeeded.
    pub(crate) available: bool,
    /// First line of `wsl.exe --version` output when available.
    pub(crate) version: Option<String>,
    /// Failure description when unavailable.
    pub(crate) error: Option<String>,
}

/// Installed WSL distribution row (`WslInstalledDistro` in `contract.ts`).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WslInstalledDistro {
    /// Distribution name.
    pub(crate) name: String,
    /// WSL version (`1` or `2`), if parsed.
    pub(crate) version: Option<u32>,
    /// Whether marked with `*` as default distribution.
    pub(crate) is_default: bool,
}

/// Online installable distribution entry (`WslOnlineDistro` in `contract.ts`).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WslOnlineDistro {
    /// Short distro identifier passed to `wsl --install -d <name>`.
    pub(crate) name: String,
    /// Friendly display label.
    pub(crate) label: String,
}

/// Execution capability probe for an installed distro (`WslDistroProbe` in `contract.ts`).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WslDistroProbe {
    /// Distribution name.
    pub(crate) name: String,
    /// Whether `/bin/true` succeeded inside the distro.
    pub(crate) can_execute: bool,
    /// Whether `bash` is available.
    pub(crate) has_bash: bool,
    /// Whether `curl` is available.
    pub(crate) has_curl: bool,
    /// Error message when execution failed.
    pub(crate) error: Option<String>,
}

/// Installed CLI inspection inside a distro (`WslOpencodeCheck` in `contract.ts`).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WslOpencodeCheck {
    /// Distribution name.
    pub(crate) distro: String,
    /// Discovered absolute binary path inside the distro, if present.
    pub(crate) resolved_path: Option<String>,
    /// Reported CLI version string.
    pub(crate) version: Option<String>,
    /// Expected desktop version string.
    pub(crate) expected_version: Option<String>,
    /// Whether installed CLI version matches the desktop version.
    pub(crate) matches_desktop: Option<bool>,
    /// Error message when missing or non-executable.
    pub(crate) error: Option<String>,
}

/// Configured WSL server combined with live runtime state (`WslServerItem` in `contract.ts`).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WslServerItem {
    /// Persisted server identity.
    pub(crate) config: WslServerConfig,
    /// Live runtime status.
    pub(crate) runtime: WslServerRuntime,
}

/// Complete serialized state published over `PluginStateChanged` (`WslServersState` in `contract.ts`).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WslServersState {
    /// Cached `wsl --version` probe result.
    pub(crate) runtime: Option<WslRuntimeCheck>,
    /// Installed WSL distributions.
    pub(crate) installed: Vec<WslInstalledDistro>,
    /// Online catalog distributions.
    pub(crate) online: Vec<WslOnlineDistro>,
    /// Per-distro execution probes keyed by distro name.
    pub(crate) distro_probes: HashMap<String, WslDistroProbe>,
    /// Per-distro CLI checks keyed by distro name.
    pub(crate) opencode_checks: HashMap<String, WslOpencodeCheck>,
    /// Whether WSL installation completed and Windows requires a reboot before use.
    pub(crate) pending_restart: bool,
    /// Configured WSL server entries and their live statuses.
    pub(crate) servers: Vec<WslServerItem>,
    /// Host-wide job state (`"idle"` or `"busy"`).
    pub(crate) host_job: String,
    /// Active per-distro jobs keyed by distro name.
    pub(crate) distro_jobs: HashMap<String, WslDistroJob>,
}

struct RunningWslSidecar {
    generation: u64,
    child: Child,
    proxy: LoopbackProxy,
    monitor: tokio::task::JoinHandle<()>,
}

struct WslInner {
    state: WslServersState,
    next_generation: u64,
    running: HashMap<String, RunningWslSidecar>,
}

/// Native Rust WSL plugin host registered on `AppState`.
pub struct WslHost {
    storage: Arc<DesktopStorage>,
    inner: Arc<StdMutex<WslInner>>,
}

impl WslHost {
    /// Creates a new WSL host, loading persisted WSL distros from desktop SQLite storage.
    #[must_use]
    pub fn new(storage: Arc<DesktopStorage>) -> Self {
        let saved = load_saved_servers(&storage);
        let servers = saved
            .into_iter()
            .map(|config| WslServerItem {
                config,
                runtime: WslServerRuntime::Stopped,
            })
            .collect();

        let runtime = if cfg!(target_os = "windows") {
            None
        } else {
            Some(WslRuntimeCheck {
                available: false,
                version: None,
                error: Some("WSL is only available on Windows.".to_owned()),
            })
        };

        let state = WslServersState {
            runtime,
            installed: Vec::new(),
            online: Vec::new(),
            distro_probes: HashMap::new(),
            opencode_checks: HashMap::new(),
            pending_restart: false,
            servers,
            host_job: "idle".to_owned(),
            distro_jobs: HashMap::new(),
        };

        Self {
            storage,
            inner: Arc::new(StdMutex::new(WslInner {
                state,
                next_generation: 1,
                running: HashMap::new(),
            })),
        }
    }

    /// Returns the current `WslServersState` serialized as JSON for `PluginSubscribe`.
    #[must_use]
    pub fn state_snapshot(&self) -> Value {
        self.inner
            .lock()
            .ok()
            .and_then(|g| serde_json::to_value(&g.state).ok())
            .unwrap_or(Value::Null)
    }

    /// Starts any saved WSL servers in the background when launching on Windows.
    pub fn start_configured_servers(&self, app: &AppHandle) {
        if !cfg!(target_os = "windows") {
            return;
        }
        let ids: Vec<String> = self
            .inner
            .lock()
            .map(|g| {
                g.state
                    .servers
                    .iter()
                    .map(|s| s.config.id.clone())
                    .collect()
            })
            .unwrap_or_default();

        for id in ids {
            let inner = Arc::clone(&self.inner);
            let app_clone = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(err) = start_server_inner(&app_clone, &inner, &id).await {
                    warn!(server_id = %id, error = %err, "auto-start WSL server failed");
                }
            });
        }
    }

    /// Dispatches a `PluginCall` targeting `ipc == "wsl"`.
    pub async fn handle_call(
        &self,
        app: &AppHandle,
        method: &str,
        input: Value,
    ) -> DesktopResult<Value> {
        debug!(method = %method, "wsl PluginCall");
        match method {
            "probeRuntime" => {
                self.probe_runtime(app).await?;
                Ok(Value::Null)
            }
            "refreshDistros" => {
                self.refresh_distros(app).await?;
                Ok(Value::Null)
            }
            "installWsl" => {
                self.install_wsl(app).await?;
                Ok(Value::Null)
            }
            "installDistro" => {
                let name = require_string(&input, "name")?;
                self.install_distro(app, &name).await?;
                Ok(Value::Null)
            }
            "probeAddable" => {
                let distros = input
                    .get("distros")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                self.probe_addable(app, distros).await?;
                Ok(Value::Null)
            }
            "installOpencode" => {
                let name = require_string(&input, "name")?;
                self.install_opencode(app, &name).await?;
                Ok(Value::Null)
            }
            "addServer" => {
                let distro = require_string(&input, "distro")?;
                let config = self.add_server(app, &distro).await?;
                Ok(serde_json::to_value(config)?)
            }
            "removeServer" => {
                let id = require_string(&input, "id")?;
                self.remove_server(app, &id).await?;
                Ok(Value::Null)
            }
            "startServer" => {
                let id = require_string(&input, "id")?;
                start_server_inner(app, &self.inner, &id).await?;
                Ok(Value::Null)
            }
            other => Err(DesktopError::Plugin {
                code: "unsupported".into(),
                message: format!("unknown wsl plugin method `{other}`"),
            }),
        }
    }

    /// Cleanly terminates every active WSL sidecar process and loopback proxy on app exit.
    pub async fn shutdown(&self) {
        let active: Vec<RunningWslSidecar> = self
            .inner
            .lock()
            .map(|mut g| g.running.drain().map(|(_, v)| v).collect())
            .unwrap_or_default();

        for mut handle in active {
            handle.monitor.abort();
            handle.proxy.stop();
            let _ = handle.child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(3), handle.child.wait()).await;
        }
    }

    async fn probe_runtime(&self, app: &AppHandle) -> DesktopResult<()> {
        set_host_job(app, &self.inner, "busy");
        let check = run_probe_runtime().await;
        if let Ok(mut g) = self.inner.lock() {
            g.state.runtime = Some(check);
            "idle".clone_into(&mut g.state.host_job);
        }
        emit_state(app, &self.inner);
        Ok(())
    }

    async fn refresh_distros(&self, app: &AppHandle) -> DesktopResult<()> {
        ensure_windows()?;
        set_host_job(app, &self.inner, "busy");
        let res = run_list_distros().await;
        match res {
            Ok((installed, online)) => {
                if let Ok(mut g) = self.inner.lock() {
                    g.state.installed = installed;
                    g.state.online = online;
                    "idle".clone_into(&mut g.state.host_job);
                }
                emit_state(app, &self.inner);
                Ok(())
            }
            Err(err) => {
                set_host_job(app, &self.inner, "idle");
                Err(err)
            }
        }
    }

    async fn install_wsl(&self, app: &AppHandle) -> DesktopResult<()> {
        ensure_windows()?;
        set_host_job(app, &self.inner, "busy");
        let script = [
            "$ErrorActionPreference = 'Stop'",
            "$process = Start-Process -FilePath 'wsl.exe' -Verb RunAs -ArgumentList @('--install','--no-distribution') -Wait -PassThru",
            "if ($null -ne $process.ExitCode) { exit $process.ExitCode }",
        ]
        .join("; ");

        let install_res = run_powershell(&script, INSTALL_WSL_TIMEOUT).await;
        match install_res {
            Ok(out) if out.code == Some(0) => {
                let runtime = run_probe_runtime().await;
                let pending_restart = !runtime.available;
                if let Ok(mut g) = self.inner.lock() {
                    g.state.runtime = Some(runtime);
                    g.state.pending_restart = pending_restart;
                    "idle".clone_into(&mut g.state.host_job);
                }
                emit_state(app, &self.inner);
                Ok(())
            }
            Ok(out) => {
                set_host_job(app, &self.inner, "idle");
                let msg = summarize_output(&out.stderr, &out.stdout, "Failed to install WSL.");
                Err(DesktopError::Plugin {
                    code: "wsl_install_failed".into(),
                    message: msg,
                })
            }
            Err(err) => {
                set_host_job(app, &self.inner, "idle");
                Err(err)
            }
        }
    }

    async fn install_distro(&self, app: &AppHandle, distro: &str) -> DesktopResult<()> {
        ensure_windows()?;
        set_distro_job(app, &self.inner, distro, Some(WslDistroJob::Installing));
        let args = ["--install", "-d", distro, "--web-download", "--no-launch"];
        let install_res = run_wsl(&args, INSTALL_WSL_TIMEOUT).await;
        match install_res {
            Ok(out) if out.code == Some(0) => {
                let lists = run_list_distros().await.ok();
                let probe = run_probe_distro(distro).await;
                let check = run_inspect_cli(distro).await;
                if let Ok(mut g) = self.inner.lock() {
                    if let Some((installed, online)) = lists {
                        g.state.installed = installed;
                        g.state.online = online;
                    }
                    g.state.distro_probes.insert(distro.to_owned(), probe);
                    g.state.opencode_checks.insert(distro.to_owned(), check);
                    g.state.distro_jobs.remove(distro);
                }
                emit_state(app, &self.inner);
                Ok(())
            }
            Ok(out) => {
                set_distro_job(app, &self.inner, distro, None);
                let msg = summarize_output(
                    &out.stderr,
                    &out.stdout,
                    &format!("Failed to install WSL distribution `{distro}`."),
                );
                Err(DesktopError::Plugin {
                    code: "wsl_distro_install_failed".into(),
                    message: msg,
                })
            }
            Err(err) => {
                set_distro_job(app, &self.inner, distro, None);
                Err(err)
            }
        }
    }

    async fn probe_addable(&self, app: &AppHandle, distros: Vec<String>) -> DesktopResult<()> {
        ensure_windows()?;
        let mut unique = Vec::new();
        for distro in distros {
            if !unique.contains(&distro) {
                unique.push(distro);
            }
        }
        if unique.is_empty() {
            return Ok(());
        }

        for distro in &unique {
            set_distro_job(app, &self.inner, distro, Some(WslDistroJob::Probing));
        }

        let mut handles = Vec::with_capacity(unique.len());
        for distro in unique {
            let app_clone = app.clone();
            let inner = Arc::clone(&self.inner);
            handles.push(tokio::spawn(async move {
                let probe = run_probe_distro(&distro).await;
                let check = if probe.can_execute {
                    Some(run_inspect_cli(&distro).await)
                } else {
                    None
                };
                if let Ok(mut g) = inner.lock() {
                    g.state.distro_probes.insert(distro.clone(), probe);
                    if let Some(cli) = check {
                        g.state.opencode_checks.insert(distro.clone(), cli);
                    }
                    g.state.distro_jobs.remove(&distro);
                }
                emit_state(&app_clone, &inner);
            }));
        }

        for handle in handles {
            let _ = handle.await;
        }
        Ok(())
    }

    async fn install_opencode(&self, app: &AppHandle, distro: &str) -> DesktopResult<()> {
        ensure_windows()?;
        set_distro_job(app, &self.inner, distro, Some(WslDistroJob::Updating));

        let expected = desktop_version();
        let script = build_install_cli_script(&expected);
        let args = wsl_exec_args(distro, &["bash", "-lc", &script]);
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let res = run_wsl(&arg_refs, INSTALL_WSL_TIMEOUT).await;

        let check = run_inspect_cli(distro).await;
        if let Ok(mut g) = self.inner.lock() {
            g.state
                .opencode_checks
                .insert(distro.to_owned(), check.clone());
            g.state.distro_jobs.remove(distro);
        }
        emit_state(app, &self.inner);

        match res {
            Ok(out) if out.code == Some(0) => {
                if check.resolved_path.is_some() {
                    Ok(())
                } else {
                    Err(DesktopError::Plugin {
                        code: "wsl_cli_install_failed".into(),
                        message: format!(
                            "Pigu CLI installation in `{distro}` finished but executable was not found."
                        ),
                    })
                }
            }
            Ok(out) => Err(DesktopError::Plugin {
                code: "wsl_cli_install_failed".into(),
                message: summarize_output(
                    &out.stderr,
                    &out.stdout,
                    &format!("Failed to install Pigu CLI in `{distro}`."),
                ),
            }),
            Err(err) => Err(err),
        }
    }

    async fn add_server(&self, app: &AppHandle, distro: &str) -> DesktopResult<WslServerConfig> {
        ensure_windows()?;
        let config = WslServerConfig {
            id: wsl_server_id_for_distro(distro),
            distro: distro.to_owned(),
        };

        let configs_to_save: Vec<WslServerConfig> = {
            let mut g = self
                .inner
                .lock()
                .map_err(|_| DesktopError::Sidecar("wsl mutex poisoned".into()))?;
            if g.state
                .servers
                .iter()
                .any(|item| item.config.id == config.id || item.config.distro == config.distro)
            {
                return Err(DesktopError::Plugin {
                    code: "already_added".into(),
                    message: format!("WSL distribution `{distro}` is already added."),
                });
            }
            g.state.servers.push(WslServerItem {
                config: config.clone(),
                runtime: WslServerRuntime::Starting,
            });
            g.state.servers.iter().map(|s| s.config.clone()).collect()
        };

        persist_saved_servers(&self.storage, &configs_to_save)?;
        emit_state(app, &self.inner);

        start_server_inner(app, &self.inner, &config.id).await?;
        Ok(config)
    }

    async fn remove_server(&self, app: &AppHandle, id: &str) -> DesktopResult<()> {
        let (distro, running_handle) = {
            let mut g = self
                .inner
                .lock()
                .map_err(|_| DesktopError::Sidecar("wsl mutex poisoned".into()))?;
            let distro = g
                .state
                .servers
                .iter()
                .find(|s| s.config.id == id)
                .map(|s| s.config.distro.clone());
            if let Some(ref d) = distro {
                g.state
                    .distro_jobs
                    .insert(d.clone(), WslDistroJob::Removing);
            }
            let running = g.running.remove(id);
            (distro, running)
        };
        emit_state(app, &self.inner);

        if let Some(mut handle) = running_handle {
            handle.monitor.abort();
            handle.proxy.stop();
            let _ = handle.child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(3), handle.child.wait()).await;
        }

        let configs_to_save: Vec<WslServerConfig> = {
            let mut g = self
                .inner
                .lock()
                .map_err(|_| DesktopError::Sidecar("wsl mutex poisoned".into()))?;
            g.state.servers.retain(|s| s.config.id != id);
            if let Some(ref d) = distro {
                g.state.distro_jobs.remove(d);
            }
            g.state.servers.iter().map(|s| s.config.clone()).collect()
        };

        persist_saved_servers(&self.storage, &configs_to_save)?;
        emit_state(app, &self.inner);
        if let Some(d) = distro {
            info!(distro = %d, "removed WSL server");
        }
        Ok(())
    }
}

async fn start_server_inner(
    app: &AppHandle,
    inner: &Arc<StdMutex<WslInner>>,
    id: &str,
) -> DesktopResult<()> {
    ensure_windows()?;

    let (distro, generation, prev_running) = {
        let mut g = inner
            .lock()
            .map_err(|_| DesktopError::Sidecar("wsl mutex poisoned".into()))?;
        let Some(item) = g.state.servers.iter_mut().find(|s| s.config.id == id) else {
            return Err(DesktopError::Plugin {
                code: "not_found".into(),
                message: format!("WSL server `{id}` not found."),
            });
        };
        let distro = item.config.distro.clone();
        item.runtime = WslServerRuntime::Starting;
        g.state
            .distro_jobs
            .insert(distro.clone(), WslDistroJob::Starting);
        let generation = g.next_generation;
        g.next_generation = g.next_generation.wrapping_add(1).max(1);
        let prev = g.running.remove(id);
        (distro, generation, prev)
    };

    if let Some(mut old) = prev_running {
        old.monitor.abort();
        old.proxy.stop();
        let _ = old.child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(3), old.child.wait()).await;
    }

    emit_state(app, inner);

    let spawn_result = spawn_wsl_sidecar(&distro).await;
    match spawn_result {
        Ok((child, proxy)) => {
            let proxy_origin = proxy.origin.clone();
            let monitor = spawn_exit_monitor(
                app.clone(),
                Arc::clone(inner),
                id.to_owned(),
                distro.clone(),
                generation,
            );

            let orphaned = {
                let mut g = inner
                    .lock()
                    .map_err(|_| DesktopError::Sidecar("wsl mutex poisoned".into()))?;
                g.state.distro_jobs.remove(&distro);
                if let Some(item) = g.state.servers.iter_mut().find(|s| s.config.id == id) {
                    item.runtime = WslServerRuntime::Ready {
                        url: proxy_origin.clone(),
                        password: None,
                    };
                    g.running.insert(
                        id.to_owned(),
                        RunningWslSidecar {
                            generation,
                            child,
                            proxy,
                            monitor,
                        },
                    );
                    None
                } else {
                    Some((child, proxy, monitor))
                }
            };

            if let Some((mut orphan_child, mut orphan_proxy, orphan_monitor)) = orphaned {
                orphan_monitor.abort();
                orphan_proxy.stop();
                let _ = orphan_child.start_kill();
                let _ = tokio::time::timeout(Duration::from_secs(3), orphan_child.wait()).await;
                return Ok(());
            }

            info!(distro = %distro, proxy = %proxy_origin, "WSL sidecar proxy ready");
            emit_state(app, inner);
            Ok(())
        }
        Err(err) => {
            let msg = err.to_string();
            if let Ok(mut g) = inner.lock() {
                g.state.distro_jobs.remove(&distro);
                if let Some(item) = g.state.servers.iter_mut().find(|s| s.config.id == id) {
                    item.runtime = WslServerRuntime::Failed {
                        message: msg.clone(),
                    };
                }
            }
            emit_state(app, inner);
            Err(DesktopError::Plugin {
                code: "wsl_start_failed".into(),
                message: msg,
            })
        }
    }
}

fn spawn_exit_monitor(
    app: AppHandle,
    inner: Arc<StdMutex<WslInner>>,
    id: String,
    distro: String,
    generation: u64,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let exited: Option<String> = {
                let Ok(mut g) = inner.lock() else {
                    return;
                };
                let Some(handle) = g.running.get_mut(&id) else {
                    return;
                };
                if handle.generation != generation {
                    return;
                }
                match handle.child.try_wait() {
                    Ok(Some(status)) => {
                        let msg =
                            format!("WSL server in `{distro}` exited unexpectedly ({status}).");
                        if let Some(mut removed) = g.running.remove(&id) {
                            removed.proxy.stop();
                        }
                        if let Some(item) = g.state.servers.iter_mut().find(|s| s.config.id == id) {
                            item.runtime = WslServerRuntime::Failed {
                                message: msg.clone(),
                            };
                        }
                        Some(msg)
                    }
                    Ok(None) => None,
                    Err(err) => Some(err.to_string()),
                }
            };

            if let Some(reason) = exited {
                warn!(distro = %distro, reason = %reason, "WSL sidecar exited");
                emit_state(&app, &inner);
                return;
            }
        }
    })
}

async fn spawn_wsl_sidecar(distro: &str) -> DesktopResult<(Child, LoopbackProxy)> {
    let cli_path = run_resolve_cli(distro).await?.ok_or_else(|| {
        DesktopError::Sidecar(format!(
            "Pigu/OpenCode CLI is not installed in WSL distro `{distro}`."
        ))
    })?;

    let port = pick_free_loopback_port().await?;
    let password = generate_secret_hex();
    let log_level = if cfg!(debug_assertions) {
        "info"
    } else {
        "warn"
    };

    let script = [
        "set -euo pipefail".to_owned(),
        "cd \"$HOME\" || cd /".to_owned(),
        "PATH=$(awk -v RS=: -v ORS=: '$0 !~ /^\\/mnt\\//' <<<\"$PATH\" | sed \"s/:$//\")"
            .to_owned(),
        "export PATH".to_owned(),
        "export WSLENV=".to_owned(),
        "export OPENCODE_EXPERIMENTAL_DISABLE_FILEWATCHER=true".to_owned(),
        "export OPENCODE_CLIENT=desktop".to_owned(),
        format!("export OPENCODE_SERVER_PASSWORD={}", shell_quote(&password)),
        "export XDG_STATE_HOME=\"$HOME/.local/state\"".to_owned(),
        format!(
            "exec {} --log-level {} serve --hostname 0.0.0.0 --port {}",
            shell_quote(&cli_path),
            log_level,
            port
        ),
    ]
    .join("\n");

    let args = wsl_exec_args(distro, &["bash", "-se"]);
    let mut cmd = build_hidden_command(wsl_executable());
    cmd.args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let mut child = cmd.spawn().map_err(|err| {
        DesktopError::Sidecar(format!("failed to spawn wsl sidecar for `{distro}`: {err}"))
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(script.as_bytes()).await;
        let _ = stdin.write_all(b"\n").await;
        let _ = stdin.shutdown().await;
    }

    let upstream_origin = format!("http://127.0.0.1:{port}");
    let auth_header = basic_auth_header(&password);

    let deadline = tokio::time::Instant::now() + HEALTH_POLL_TIMEOUT;
    let mut healthy = false;
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(DesktopError::Sidecar(format!(
                "WSL sidecar in `{distro}` exited before becoming healthy ({status})."
            )));
        }
        if check_wsl_health(&upstream_origin, &auth_header).await {
            healthy = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    if !healthy {
        let _ = child.start_kill();
        let _ = child.wait().await;
        return Err(DesktopError::Sidecar(format!(
            "Timed out waiting for WSL server in `{distro}` to become ready."
        )));
    }

    let proxy = spawn_loopback_proxy(ProxyConfig {
        upstream_origin,
        authorization: Some(auth_header),
        isolate_cookies: false,
        html_patcher: None,
        enable_cors: true,
        preserve_host: false,
        preferred_port: None,
    })
    .await?;

    Ok((child, proxy))
}

async fn check_wsl_health(origin: &str, auth_header: &str) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
    else {
        return false;
    };

    for path in ["/api/info", "/global/health"] {
        let url = format!("{origin}{path}");
        if let Ok(resp) = client
            .get(&url)
            .header(reqwest::header::AUTHORIZATION, auth_header)
            .send()
            .await
            && resp.status().is_success()
        {
            return true;
        }
    }
    false
}

async fn run_probe_runtime() -> WslRuntimeCheck {
    if !cfg!(target_os = "windows") {
        return WslRuntimeCheck {
            available: false,
            version: None,
            error: Some("WSL is only available on Windows.".to_owned()),
        };
    }

    match run_wsl(&["--version"], DEFAULT_WSL_TIMEOUT).await {
        Ok(out) if out.code == Some(0) => WslRuntimeCheck {
            available: true,
            version: first_non_empty_line(&out.stdout),
            error: None,
        },
        Ok(out) => WslRuntimeCheck {
            available: false,
            version: None,
            error: Some(summarize_output(
                &out.stderr,
                &out.stdout,
                "WSL is not available on this machine.",
            )),
        },
        Err(err) => WslRuntimeCheck {
            available: false,
            version: None,
            error: Some(err.to_string()),
        },
    }
}

async fn run_list_distros() -> DesktopResult<(Vec<WslInstalledDistro>, Vec<WslOnlineDistro>)> {
    let (installed_res, online_res) = tokio::join!(
        run_wsl(&["--list", "--verbose"], DEFAULT_WSL_TIMEOUT),
        run_wsl(&["--list", "--online"], DEFAULT_WSL_TIMEOUT),
    );

    let installed_out = installed_res?;
    if installed_out.code != Some(0) {
        return Err(DesktopError::Plugin {
            code: "wsl_list_installed_failed".into(),
            message: summarize_output(
                &installed_out.stderr,
                &installed_out.stdout,
                "Failed to list installed WSL distributions.",
            ),
        });
    }

    let online = match online_res {
        Ok(out) if out.code == Some(0) => parse_online_distros(&out.stdout),
        _ => Vec::new(),
    };

    Ok((parse_installed_distros(&installed_out.stdout), online))
}

async fn run_probe_distro(name: &str) -> WslDistroProbe {
    let exec_args = wsl_exec_args(name, &["/bin/true"]);
    let exec_refs: Vec<&str> = exec_args.iter().map(String::as_str).collect();
    match run_wsl(&exec_refs, DEFAULT_WSL_TIMEOUT).await {
        Ok(out) if out.code == Some(0) => {}
        Ok(out) => {
            return WslDistroProbe {
                name: name.to_owned(),
                can_execute: false,
                has_bash: false,
                has_curl: false,
                error: Some(summarize_output(
                    &out.stderr,
                    &out.stdout,
                    "Unable to execute commands in this WSL distribution.",
                )),
            };
        }
        Err(err) => {
            return WslDistroProbe {
                name: name.to_owned(),
                can_execute: false,
                has_bash: false,
                has_curl: false,
                error: Some(err.to_string()),
            };
        }
    }

    let bash_args = wsl_exec_args(
        name,
        &[
            "sh",
            "-lc",
            "command -v bash >/dev/null && printf yes || printf no",
        ],
    );
    let curl_args = wsl_exec_args(
        name,
        &[
            "sh",
            "-lc",
            "command -v curl >/dev/null && printf yes || printf no",
        ],
    );
    let bash_refs: Vec<&str> = bash_args.iter().map(String::as_str).collect();
    let curl_refs: Vec<&str> = curl_args.iter().map(String::as_str).collect();

    let (bash_outcome, curl_outcome) = tokio::join!(
        run_wsl(&bash_refs, DEFAULT_WSL_TIMEOUT),
        run_wsl(&curl_refs, DEFAULT_WSL_TIMEOUT),
    );

    let has_bash = bash_outcome.is_ok_and(|o| o.code == Some(0) && o.stdout.trim() == "yes");
    let has_curl = curl_outcome.is_ok_and(|o| o.code == Some(0) && o.stdout.trim() == "yes");

    WslDistroProbe {
        name: name.to_owned(),
        can_execute: true,
        has_bash,
        has_curl,
        error: None,
    }
}

async fn run_resolve_cli(distro: &str) -> DesktopResult<Option<String>> {
    let discover_script = r#"cli=""
for cand in "$HOME/.opencode/bin/pigu" "$HOME/.opencode/bin/opencode" "$HOME/.pigu/bin/pigu"; do
  if [ -z "$cli" ] && [ -x "$cand" ]; then cli="$cand"; fi
done
if [ -z "$cli" ]; then cli=$(command -v pigu 2>/dev/null || command -v opencode 2>/dev/null || true); fi
if [ -n "$cli" ]; then printf '%s\n' "$cli"; fi
"#;
    let args = wsl_exec_args(distro, &["sh", "-lc", discover_script]);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = run_wsl(&refs, DEFAULT_WSL_TIMEOUT).await?;
    Ok(first_non_empty_line(&out.stdout))
}

async fn run_inspect_cli(distro: &str) -> WslOpencodeCheck {
    let expected = desktop_version();
    let resolved = run_resolve_cli(distro).await.ok().flatten();
    let Some(resolved_path) = resolved else {
        return WslOpencodeCheck {
            distro: distro.to_owned(),
            resolved_path: None,
            version: None,
            expected_version: Some(expected),
            matches_desktop: None,
            error: Some("Pigu/OpenCode CLI is not installed in this distribution.".to_owned()),
        };
    };

    let version_script = format!(
        "if [ -x {cmd} ]; then {cmd} --version 2>/dev/null || true; fi",
        cmd = shell_quote(&resolved_path)
    );
    let args = wsl_exec_args(distro, &["sh", "-lc", &version_script]);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let version = run_wsl(&refs, DEFAULT_WSL_TIMEOUT)
        .await
        .ok()
        .and_then(|out| parse_cli_version(&out.stdout));

    let Some(version) = version else {
        return WslOpencodeCheck {
            distro: distro.to_owned(),
            resolved_path: Some(resolved_path),
            version: None,
            expected_version: Some(expected),
            matches_desktop: None,
            error: Some("Unable to run Pigu/OpenCode CLI in this distribution.".to_owned()),
        };
    };

    let matches = version == expected;
    WslOpencodeCheck {
        distro: distro.to_owned(),
        resolved_path: Some(resolved_path),
        version: Some(version),
        expected_version: Some(expected),
        matches_desktop: Some(matches),
        error: None,
    }
}

struct CmdOutput {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

async fn run_wsl(args: &[&str], timeout: Duration) -> DesktopResult<CmdOutput> {
    run_hidden_cmd(wsl_executable(), args, timeout).await
}

async fn run_powershell(script: &str, timeout: Duration) -> DesktopResult<CmdOutput> {
    let args = [
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        script,
    ];
    run_hidden_cmd(PathBuf::from("powershell.exe"), &args, timeout).await
}

async fn run_hidden_cmd(
    program: PathBuf,
    args: &[&str],
    timeout: Duration,
) -> DesktopResult<CmdOutput> {
    let mut cmd = build_hidden_command(program.clone());
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let output = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| {
            DesktopError::Sidecar(format!(
                "Timed out running {} {}",
                program.display(),
                args.join(" ")
            ))
        })?
        .map_err(|err| {
            DesktopError::Sidecar(format!("Failed to run {}: {err}", program.display()))
        })?;

    Ok(CmdOutput {
        code: output.status.code(),
        stdout: decode_wsl_output(&output.stdout),
        stderr: decode_wsl_output(&output.stderr),
    })
}

fn build_hidden_command(program: PathBuf) -> Command {
    let cmd = Command::new(program);
    #[cfg(windows)]
    let cmd = {
        use std::os::windows::process::CommandExt;
        let mut c = cmd;
        c.creation_flags(0x0800_0000);
        c
    };
    cmd
}

fn wsl_executable() -> PathBuf {
    #[cfg(windows)]
    {
        for key in ["SystemRoot", "windir"] {
            if let Some(root) = std::env::var_os(key) {
                let candidate = PathBuf::from(root).join("System32").join("wsl.exe");
                if candidate.is_file() {
                    return candidate;
                }
            }
        }
        PathBuf::from("wsl.exe")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("wsl")
    }
}

fn wsl_exec_args(distro: &str, args: &[&str]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len() + 3);
    out.push("-d".to_owned());
    out.push(distro.to_owned());
    out.push("--exec".to_owned());
    out.extend(args.iter().map(|s| (*s).to_owned()));
    out
}

fn build_install_cli_script(version: &str) -> String {
    let quoted_ver = shell_quote(version);
    format!("set -eu\ncurl -fsSL {PIGU_INSTALLER_URL} | bash -s -- --version {quoted_ver}\n")
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn wsl_server_id_for_distro(distro: &str) -> String {
    format!("wsl:{distro}")
}

fn desktop_version() -> String {
    env!("CARGO_PKG_VERSION")
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_owned()
}

fn ensure_windows() -> DesktopResult<()> {
    if cfg!(target_os = "windows") {
        Ok(())
    } else {
        Err(DesktopError::Plugin {
            code: "unavailable".into(),
            message: "WSL is only available on Windows.".into(),
        })
    }
}

fn require_string(input: &Value, key: &str) -> DesktopResult<String> {
    input
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| DesktopError::InvalidArgument(format!("missing string field `{key}`")))
}

fn set_host_job(app: &AppHandle, inner: &Arc<StdMutex<WslInner>>, job: &str) {
    if let Ok(mut g) = inner.lock() {
        job.clone_into(&mut g.state.host_job);
    }
    emit_state(app, inner);
}

fn set_distro_job(
    app: &AppHandle,
    inner: &Arc<StdMutex<WslInner>>,
    distro: &str,
    job: Option<WslDistroJob>,
) {
    if let Ok(mut g) = inner.lock() {
        match job {
            Some(j) => {
                g.state.distro_jobs.insert(distro.to_owned(), j);
            }
            None => {
                g.state.distro_jobs.remove(distro);
            }
        }
    }
    emit_state(app, inner);
}

fn emit_state(app: &AppHandle, inner: &Arc<StdMutex<WslInner>>) {
    let state = inner
        .lock()
        .ok()
        .and_then(|g| serde_json::to_value(&g.state).ok());
    if let Some(state) = state {
        let _ = app.emit_to(
            "main",
            "desktop-event",
            json!({
                "_tag": "PluginStateChanged",
                "ipc": "wsl",
                "state": state,
            }),
        );
    }
}

fn load_saved_servers(storage: &DesktopStorage) -> Vec<WslServerConfig> {
    let Ok(snap) = storage.items(STORAGE_NAMESPACE) else {
        return Vec::new();
    };
    let Some(raw) = snap.items.get(STORAGE_SERVERS_KEY) else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_str::<Vec<Value>>(raw) else {
        return Vec::new();
    };
    parsed
        .into_iter()
        .filter_map(|val| {
            let distro = val.get("distro")?.as_str()?.trim();
            if distro.is_empty() {
                return None;
            }
            let id = val
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map_or_else(|| wsl_server_id_for_distro(distro), str::to_owned);
            Some(WslServerConfig {
                id,
                distro: distro.to_owned(),
            })
        })
        .collect()
}

fn persist_saved_servers(
    storage: &DesktopStorage,
    servers: &[WslServerConfig],
) -> DesktopResult<()> {
    let serialized = serde_json::to_string(servers)?;
    let mut insert = HashMap::new();
    insert.insert(STORAGE_SERVERS_KEY.to_owned(), serialized);
    storage.update(STORAGE_NAMESPACE, &insert, &[])?;
    Ok(())
}

async fn pick_free_loopback_port() -> DesktopResult<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    Ok(listener.local_addr()?.port())
}

fn generate_secret_hex() -> String {
    let mut bytes = [0_u8; 24];
    rand::rng().fill(&mut bytes);
    hex::encode(bytes)
}

fn basic_auth_header(password: &str) -> String {
    let raw = format!("opencode:{password}");
    let encoded = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
    format!("Basic {encoded}")
}

fn first_non_empty_line(value: &str) -> Option<String> {
    value
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

fn summarize_output(stderr: &str, stdout: &str, fallback: &str) -> String {
    let preferred = if stderr.trim().is_empty() {
        stdout
    } else {
        stderr
    };
    let lines: Vec<&str> = preferred
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        fallback.to_owned()
    } else {
        lines.join("\n")
    }
}

/// Decodes raw bytes from `wsl.exe` which emits UTF-16LE (often without BOM) or UTF-8.
fn decode_wsl_output(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }

    let has_utf16le_bom = bytes.len() >= 2 && bytes[0] == 0xff && bytes[1] == 0xfe;
    let pairs = bytes.len() / 2;
    let looks_utf16le = if has_utf16le_bom {
        true
    } else if pairs >= 2 {
        let odd_zeros = (0..pairs).filter(|&i| bytes[i * 2 + 1] == 0).count();
        let even_zeros = (0..pairs).filter(|&i| bytes[i * 2] == 0).count();
        odd_zeros >= pairs.div_ceil(3) && even_zeros * 2 <= odd_zeros
    } else {
        false
    };

    if looks_utf16le {
        let slice = if has_utf16le_bom { &bytes[2..] } else { bytes };
        let units: Vec<u16> = slice
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units)
            .trim_start_matches('\u{feff}')
            .to_owned();
    }

    String::from_utf8_lossy(bytes)
        .trim_start_matches('\u{feff}')
        .to_owned()
}

/// Parses `wsl.exe --list --verbose` output into installed distro descriptors.
fn parse_installed_distros(output: &str) -> Vec<WslInstalledDistro> {
    let mut out = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (is_default, rest) = match trimmed.strip_prefix('*') {
            Some(r) => (true, r.trim_start()),
            None => (false, trimmed),
        };
        // Columns are separated by 2+ spaces: `<NAME>  <STATE>  <VERSION>`
        let columns: Vec<&str> = split_columns(rest);
        if columns.len() < 3 {
            continue;
        }
        let name = columns[0].trim();
        let version_raw = columns[columns.len() - 1].trim();
        if name.is_empty() || name.eq_ignore_ascii_case("name") {
            continue;
        }
        let Ok(version) = version_raw.parse::<u32>() else {
            continue;
        };
        out.push(WslInstalledDistro {
            name: name.to_owned(),
            version: Some(version),
            is_default,
        });
    }
    out
}

/// Parses `wsl.exe --list --online` output into installable distro catalog entries.
fn parse_online_distros(output: &str) -> Vec<WslOnlineDistro> {
    let mut out = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let columns = split_columns(trimmed);
        if columns.len() < 2 {
            continue;
        }
        let name = columns[0].trim();
        let label = columns[1..].join(" ").trim().to_owned();
        if name.is_empty()
            || label.is_empty()
            || name.eq_ignore_ascii_case("name")
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        {
            continue;
        }
        out.push(WslOnlineDistro {
            name: name.to_owned(),
            label,
        });
    }
    out
}

fn split_columns(line: &str) -> Vec<&str> {
    let mut cols = Vec::new();
    let bytes = line.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b' ' {
            let space_start = i;
            while i < bytes.len() && bytes[i] == b' ' {
                i += 1;
            }
            if i - space_start >= 2 {
                let seg = line[start..space_start].trim();
                if !seg.is_empty() {
                    cols.push(seg);
                }
                start = i;
            }
        } else {
            i += 1;
        }
    }
    let tail = line[start..].trim();
    if !tail.is_empty() {
        cols.push(tail);
    }
    cols
}

fn parse_cli_version(output: &str) -> Option<String> {
    let line = first_non_empty_line(output)?;
    let version = match line.rfind(" v") {
        Some(idx) => &line[idx + 2..],
        None => line.trim_start_matches(['v', 'V']),
    };
    let clean = version.trim();
    if clean.is_empty() {
        None
    } else {
        Some(clean.to_owned())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn decodes_utf16le_with_and_without_bom_and_utf8() {
        let sample = "WSL version: 2.3.26.0\r\n";
        let mut utf16_no_bom = Vec::new();
        for u in sample.encode_utf16() {
            utf16_no_bom.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(decode_wsl_output(&utf16_no_bom), sample);

        let mut utf16_bom = vec![0xff, 0xfe];
        utf16_bom.extend_from_slice(&utf16_no_bom);
        assert_eq!(decode_wsl_output(&utf16_bom), sample);

        assert_eq!(decode_wsl_output(b"plain utf8\n"), "plain utf8\n");
    }

    #[test]
    fn parses_wsl_installed_distros() {
        let output = "\
  NAME                   STATE           VERSION\r
* Ubuntu-24.04           Running         2\r
  Debian                 Stopped         2\r
  LegacyLinux            Stopped         1\r
";
        let distros = parse_installed_distros(output);
        assert_eq!(
            distros,
            vec![
                WslInstalledDistro {
                    name: "Ubuntu-24.04".into(),
                    version: Some(2),
                    is_default: true,
                },
                WslInstalledDistro {
                    name: "Debian".into(),
                    version: Some(2),
                    is_default: false,
                },
                WslInstalledDistro {
                    name: "LegacyLinux".into(),
                    version: Some(1),
                    is_default: false,
                },
            ]
        );
    }

    #[test]
    fn parses_wsl_online_distros() {
        let output = "\
The following is a list of valid distributions that can be installed.\r
Install using 'wsl.exe --install <Distro>'.\r
\r
NAME                            FRIENDLY NAME\r
Ubuntu                          Ubuntu\r
Ubuntu-24.04                    Ubuntu 24.04 LTS\r
Debian                          Debian GNU/Linux\r
";
        let online = parse_online_distros(output);
        assert_eq!(
            online,
            vec![
                WslOnlineDistro {
                    name: "Ubuntu".into(),
                    label: "Ubuntu".into(),
                },
                WslOnlineDistro {
                    name: "Ubuntu-24.04".into(),
                    label: "Ubuntu 24.04 LTS".into(),
                },
                WslOnlineDistro {
                    name: "Debian".into(),
                    label: "Debian GNU/Linux".into(),
                },
            ]
        );
    }

    #[test]
    fn parses_cli_version_strings() {
        assert_eq!(
            parse_cli_version("opencode v1.1.0\n"),
            Some("1.1.0".to_owned())
        );
        assert_eq!(
            parse_cli_version("pigu v1.2.3\r\n"),
            Some("1.2.3".to_owned())
        );
        assert_eq!(parse_cli_version("1.1.0"), Some("1.1.0".to_owned()));
        assert_eq!(parse_cli_version("   \n"), None);
    }

    #[test]
    fn serializes_wsl_state_matching_contract_schema() {
        let state = WslServersState {
            runtime: Some(WslRuntimeCheck {
                available: true,
                version: Some("WSL version: 2.3.26.0".into()),
                error: None,
            }),
            installed: vec![WslInstalledDistro {
                name: "Ubuntu-24.04".into(),
                version: Some(2),
                is_default: true,
            }],
            online: vec![WslOnlineDistro {
                name: "Ubuntu-24.04".into(),
                label: "Ubuntu 24.04 LTS".into(),
            }],
            distro_probes: HashMap::new(),
            opencode_checks: HashMap::new(),
            pending_restart: false,
            servers: vec![WslServerItem {
                config: WslServerConfig {
                    id: "wsl:Ubuntu-24.04".into(),
                    distro: "Ubuntu-24.04".into(),
                },
                runtime: WslServerRuntime::Ready {
                    url: "http://127.0.0.1:41234".into(),
                    password: None,
                },
            }],
            host_job: "idle".into(),
            distro_jobs: HashMap::new(),
        };

        let val = serde_json::to_value(&state).unwrap();
        assert_eq!(val["installed"][0]["isDefault"], true);
        assert_eq!(val["pendingRestart"], false);
        assert_eq!(val["hostJob"], "idle");
        assert_eq!(val["servers"][0]["runtime"]["kind"], "ready");
        assert_eq!(
            val["servers"][0]["runtime"]["url"],
            "http://127.0.0.1:41234"
        );
        assert!(val["servers"][0]["runtime"]["password"].is_null());
    }
}
