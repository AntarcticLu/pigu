//! Managed in-app proxy core (`mihomo`), optional OS system proxy, and forced-global app relays.
//!
//! Routing is strictly separated per target inside a single `mihomo` instance:
//! - **System Proxy** (opt-in, default off): points OS HTTP/HTTPS/SOCKS proxy to `mixed-port`,
//!   honoring the user's `"rule"` or `"global"` selection, and restores OS settings automatically
//!   on stop, core exit, app quit, or crash recovery.
//! - **Pigu Desktop AI** & **Selected GUI plugins** (e.g. Pigu Work): always route through a
//!   dedicated loopback `listeners` mixed port pinned to `proxy: GLOBAL`, guaranteeing full
//!   global proxy routing even when the system proxy is off or in `"rule"` mode.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::extract::FromRequestParts;
use axum::extract::ws::{CloseFrame, Message as AxumWsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Request, State};
use axum::http::header::{
    ACCEPT_ENCODING, ACCEPT_LANGUAGE, ACCESS_CONTROL_ALLOW_CREDENTIALS,
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
    ACCESS_CONTROL_REQUEST_HEADERS, AUTHORIZATION, CONTENT_ENCODING, ORIGIN, UPGRADE, USER_AGENT,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use flate2::read::GzDecoder;
use futures_util::{SinkExt, StreamExt};
use rand::Rng;
use rustls::pki_types::ServerName;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, oneshot};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::tungstenite::Message as TungMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tracing::{info, warn};
use url::Url;
use uuid::Uuid;
use zip::ZipArchive;

use crate::error::{DesktopError, DesktopResult};
use crate::storage::DesktopStorage;

const STORAGE_NAMESPACE: &str = "pigu.net_proxy.v1";
const ROUTING_STORAGE_KEY: &str = "routing";
const PROFILES_STORAGE_KEY: &str = "profiles";
const SYSTEM_PROXY_MARKER_KEY: &str = "appliedSystemProxy";
const MIHOMO_PINNED_VERSION: &str = "v1.19.12";
const MAX_SUBSCRIPTION_BYTES: usize = 4 * 1024 * 1024;
const MAX_CORE_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;

/// Persisted routing policy controlling which targets use the managed local proxy.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NetProxyRouting {
    /// Route OS-wide applications via the native system proxy (opt-in, default false).
    #[serde(default)]
    pub(crate) apply_to_system: bool,
    /// Clash routing mode: `"rule"` (split rules) or `"global"` (all traffic via proxy).
    #[serde(default = "default_proxy_mode")]
    pub(crate) proxy_mode: String,
    /// Route Pigu Desktop's built-in Rust AI provider requests through the proxy core.
    #[serde(default)]
    pub(crate) apply_to_desktop_ai: bool,
    /// Plugin IDs opted into scoped proxy routing (e.g. `["pigu-meet"]`).
    #[serde(default = "default_enabled_plugins")]
    pub(crate) enabled_plugins: Vec<String>,
    /// Automatically start the last active profile when Pigu Desktop launches.
    #[serde(default)]
    pub(crate) auto_start: bool,
    /// Last active subscription profile ID.
    #[serde(default)]
    pub(crate) active_profile_id: Option<String>,
    /// Optional user-selected path to an existing `mihomo`/`clash` binary.
    #[serde(default)]
    pub(crate) custom_binary_path: Option<String>,
}

fn default_proxy_mode() -> String {
    "rule".to_owned()
}

fn normalize_proxy_mode(raw: &str) -> &'static str {
    if raw.trim().eq_ignore_ascii_case("global") {
        "global"
    } else {
        "rule"
    }
}

fn default_enabled_plugins() -> Vec<String> {
    vec!["pigu-meet".to_owned()]
}

impl Default for NetProxyRouting {
    fn default() -> Self {
        Self {
            apply_to_system: false,
            proxy_mode: default_proxy_mode(),
            apply_to_desktop_ai: false,
            enabled_plugins: default_enabled_plugins(),
            auto_start: false,
            active_profile_id: None,
            custom_binary_path: None,
        }
    }
}

/// Persisted marker recording an active OS system proxy applied by Pigu so crash recovery can
/// safely clear stale loopback proxy settings without disturbing other proxy software.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AppliedSystemProxy {
    port: u16,
    #[serde(default)]
    services: Vec<String>,
}

/// Stored Clash subscription or imported YAML profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredProxyProfile {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) url: String,
    pub(crate) yaml: String,
    pub(crate) updated_at: u64,
    pub(crate) node_count: usize,
}

/// Public profile summary returned to the UI (omits raw YAML body for lightweight payloads).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProxyProfileSummary {
    id: String,
    name: String,
    url: String,
    updated_at: u64,
    node_count: usize,
}

struct RunningCore {
    child: Child,
    /// System proxy mixed port (honors `mode: rule` / `mode: global`).
    mixed_port: u16,
    /// Dedicated loopback mixed listener pinned to `proxy: GLOBAL` for Pigu AI & opted-in plugins.
    app_global_port: u16,
    controller_port: u16,
    controller_secret: String,
    profile_id: String,
    core_version: String,
    traffic_shutdown: Option<oneshot::Sender<()>>,
}

impl Drop for RunningCore {
    fn drop(&mut self) {
        if let Some(tx) = self.traffic_shutdown.take() {
            let _ = tx.send(());
        }
    }
}

struct RelayHandle {
    origin: String,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl Drop for RelayHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

struct TurnBridgeHandle {
    turn_url: String,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl Drop for TurnBridgeHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

struct NetProxyInner {
    routing: NetProxyRouting,
    profiles: Vec<StoredProxyProfile>,
    running: Option<RunningCore>,
    applied_system_proxy: Option<AppliedSystemProxy>,
    last_error: Option<String>,
    origin_relays: HashMap<(String, u16), RelayHandle>,
    turn_bridges: HashMap<(String, u16), TurnBridgeHandle>,
}

/// Manages the optional `mihomo` proxy core, OS system proxy toggle, and isolated per-plugin relays.
pub struct NetProxyHost {
    storage: Arc<DesktopStorage>,
    inner: Mutex<NetProxyInner>,
}

impl NetProxyHost {
    /// Creates a new `NetProxyHost`, hydrating persisted routing rules and saved profiles.
    /// If a previous run exited unexpectedly while OS system proxy was active, restores it cleanly.
    #[must_use]
    pub fn new(storage: Arc<DesktopStorage>) -> Self {
        let routing = load_routing(&storage);
        let profiles = load_profiles(&storage);
        if let Some(stale) = load_applied_system_proxy(&storage) {
            let storage_clone = Arc::clone(&storage);
            std::thread::spawn(move || {
                clear_os_system_proxy_blocking(&stale);
                save_applied_system_proxy(&storage_clone, None);
                pigu_providers::proxy::invalidate_os_proxy_cache();
            });
        }
        Self {
            storage,
            inner: Mutex::new(NetProxyInner {
                routing,
                profiles,
                running: None,
                applied_system_proxy: None,
                last_error: None,
                origin_relays: HashMap::new(),
                turn_bridges: HashMap::new(),
            }),
        }
    }

    /// Cleanly terminates the managed `mihomo` process, restores OS system proxy if applied,
    /// closes all loopback relays, and clears the in-process AI proxy override on application exit.
    pub async fn shutdown(&self) {
        pigu_providers::proxy::set_app_http_proxy(None);
        let applied = {
            let mut guard = self.inner.lock().await;
            guard.origin_relays.clear();
            guard.turn_bridges.clear();
            if let Some(mut core) = guard.running.take() {
                info!("terminating managed pigu proxy core");
                let _ = core.child.start_kill();
                let _ = tokio::time::timeout(Duration::from_secs(3), core.child.wait()).await;
            }
            let prev = guard.applied_system_proxy.take();
            if prev.is_some() {
                save_applied_system_proxy(&self.storage, None);
            }
            prev
        };
        if let Some(prev) = applied {
            let _ = tokio::task::spawn_blocking(move || {
                clear_os_system_proxy_blocking(&prev);
            })
            .await;
            pigu_providers::proxy::invalidate_os_proxy_cache();
        }
    }

    /// Dispatches `desktop.netProxy.*` RPC calls from renderer plugins.
    pub async fn handle_call(
        &self,
        app: &AppHandle,
        method: &str,
        input: Value,
    ) -> DesktopResult<Value> {
        match method {
            "getStatus" => self.cmd_get_status().await,
            "installCore" => self.cmd_install_core(app, input).await,
            "fetchSubscription" => self.cmd_fetch_subscription(app, input).await,
            "importYaml" => self.cmd_import_yaml(app, input).await,
            "deleteSubscription" => self.cmd_delete_subscription(app, input).await,
            "start" => self.cmd_start(app, input).await,
            "stop" => self.cmd_stop(app).await,
            "setRouting" => self.cmd_set_routing(app, input).await,
            "listProxies" => self.cmd_list_proxies().await,
            "selectProxy" => self.cmd_select_proxy(app, input).await,
            "testDelay" => self.cmd_test_delay(input).await,
            "resolve" => self.cmd_resolve(input).await,
            other => Err(DesktopError::Plugin {
                code: "unsupported_method".into(),
                message: format!("unknown desktop.netProxy method: {other}"),
            }),
        }
    }

    async fn build_status_value(&self) -> Value {
        let installed_plugins = list_target_plugins(&self.storage);
        let mut guard = self.inner.lock().await;
        Self::reap_exited_core_locked(&mut guard, &self.storage);

        let bin_path = resolve_binary_path(guard.routing.custom_binary_path.as_deref());
        let installed = bin_path.is_file();
        let system_proxy_active = guard.applied_system_proxy.is_some();
        let (running, mixed_port, app_global_port, active_profile_id, core_version) =
            match &guard.running {
                Some(c) => (
                    true,
                    Some(c.mixed_port),
                    Some(c.app_global_port),
                    Some(c.profile_id.clone()),
                    Some(c.core_version.clone()),
                ),
                None => (
                    false,
                    None,
                    None,
                    guard.routing.active_profile_id.clone(),
                    None,
                ),
            };
        let profiles: Vec<ProxyProfileSummary> = guard
            .profiles
            .iter()
            .map(|p| ProxyProfileSummary {
                id: p.id.clone(),
                name: p.name.clone(),
                url: p.url.clone(),
                updated_at: p.updated_at,
                node_count: p.node_count,
            })
            .collect();

        json!({
            "installed": installed,
            "binaryPath": bin_path.to_string_lossy(),
            "coreVersion": core_version,
            "running": running,
            "systemProxyActive": system_proxy_active,
            "mixedPort": mixed_port,
            "appGlobalPort": app_global_port,
            "proxyUrl": app_global_port.map(|p| format!("http://127.0.0.1:{p}")),
            "activeProfileId": active_profile_id,
            "profiles": profiles,
            "routing": guard.routing,
            "installedPlugins": installed_plugins,
            "lastError": guard.last_error,
        })
    }

    fn reap_exited_core_locked(guard: &mut NetProxyInner, storage: &DesktopStorage) {
        if let Some(core) = guard.running.as_mut()
            && let Ok(Some(status)) = core.child.try_wait()
        {
            warn!(?status, "managed proxy core exited unexpectedly");
            guard.last_error = Some(format!("代理核心意外退出 ({status})"));
            guard.running = None;
            guard.origin_relays.clear();
            guard.turn_bridges.clear();
            pigu_providers::proxy::set_app_http_proxy(None);
            if let Some(prev) = guard.applied_system_proxy.take() {
                save_applied_system_proxy(storage, None);
                std::thread::spawn(move || {
                    clear_os_system_proxy_blocking(&prev);
                    pigu_providers::proxy::invalidate_os_proxy_cache();
                });
            }
        }
    }

    async fn sync_system_proxy(&self) -> DesktopResult<()> {
        let (desired_port, previous) = {
            let guard = self.inner.lock().await;
            let port = if guard.routing.apply_to_system {
                guard.running.as_ref().map(|c| c.mixed_port)
            } else {
                None
            };
            (port, guard.applied_system_proxy.clone())
        };

        match (desired_port, previous) {
            (Some(port), Some(ref prev)) if prev.port == port => Ok(()),
            (Some(port), prev) => {
                let applied = tokio::task::spawn_blocking(move || {
                    if let Some(old) = prev {
                        clear_os_system_proxy_blocking(&old);
                    }
                    enable_os_system_proxy_blocking(port)
                })
                .await
                .map_err(|e| DesktopError::Plugin {
                    code: "system_proxy_failed".into(),
                    message: format!("开启系统代理失败：{e}"),
                })??;
                {
                    let mut guard = self.inner.lock().await;
                    guard.applied_system_proxy = Some(applied.clone());
                    save_applied_system_proxy(&self.storage, Some(&applied));
                }
                pigu_providers::proxy::invalidate_os_proxy_cache();
                Ok(())
            }
            (None, Some(prev)) => {
                let _ = tokio::task::spawn_blocking(move || {
                    clear_os_system_proxy_blocking(&prev);
                })
                .await;
                {
                    let mut guard = self.inner.lock().await;
                    guard.applied_system_proxy = None;
                    save_applied_system_proxy(&self.storage, None);
                }
                pigu_providers::proxy::invalidate_os_proxy_cache();
                Ok(())
            }
            (None, None) => Ok(()),
        }
    }

    fn sync_ai_proxy_locked(guard: &NetProxyInner) {
        if let Some(core) = &guard.running
            && guard.routing.apply_to_desktop_ai
        {
            pigu_providers::proxy::set_app_http_proxy(Some(format!(
                "http://127.0.0.1:{}",
                core.app_global_port
            )));
        } else {
            pigu_providers::proxy::set_app_http_proxy(None);
        }
    }

    async fn emit_changed(&self, app: &AppHandle) {
        let status = self.build_status_value().await;
        let _ = app.emit_to(
            "main",
            "desktop-event",
            json!({
                "_tag": "PluginEvent",
                "ipc": "desktop.netProxy",
                "name": "changed",
                "data": status,
            }),
        );
    }

    async fn cmd_get_status(&self) -> DesktopResult<Value> {
        Ok(self.build_status_value().await)
    }

    async fn cmd_install_core(&self, app: &AppHandle, input: Value) -> DesktopResult<Value> {
        #[derive(Deserialize, Default)]
        #[serde(rename_all = "camelCase")]
        struct Req {
            download_url: Option<String>,
            local_binary_path: Option<String>,
        }
        let req: Req = serde_json::from_value(input).unwrap_or_default();

        let core_dir = default_core_dir();
        let target_bin = core_dir.join(core_binary_filename());

        if let Some(local_raw) = req.local_binary_path.filter(|s| !s.trim().is_empty()) {
            let src = PathBuf::from(local_raw.trim());
            if !src.is_file() {
                return Err(DesktopError::Plugin {
                    code: "not_found".into(),
                    message: format!("未找到本地内核文件：{}", src.display()),
                });
            }
            let target_clone = target_bin.clone();
            let dir_clone = core_dir.clone();
            tokio::task::spawn_blocking(move || {
                install_from_local_file(&src, &dir_clone, &target_clone)
            })
            .await
            .map_err(|e| DesktopError::Plugin {
                code: "install_failed".into(),
                message: format!("安装内核任务失败：{e}"),
            })??;
        } else {
            let urls = build_core_download_urls(req.download_url.as_deref())?;
            let bytes = download_core_archive(&urls).await?;
            let target_clone = target_bin.clone();
            let dir_clone = core_dir.clone();
            tokio::task::spawn_blocking(move || {
                extract_core_archive(&bytes, &dir_clone, &target_clone)
            })
            .await
            .map_err(|e| DesktopError::Plugin {
                code: "extract_failed".into(),
                message: format!("解压内核失败：{e}"),
            })??;
        }

        let version = probe_core_version(&target_bin)
            .await
            .unwrap_or_else(|| "mihomo".to_owned());
        {
            let mut guard = self.inner.lock().await;
            guard.routing.custom_binary_path = None;
            guard.last_error = None;
            save_routing(&self.storage, &guard.routing);
        }
        self.emit_changed(app).await;
        let mut status = self.build_status_value().await;
        if let Some(obj) = status.as_object_mut() {
            obj.insert("installedVersion".to_owned(), Value::String(version));
        }
        Ok(status)
    }

    async fn cmd_fetch_subscription(&self, app: &AppHandle, input: Value) -> DesktopResult<Value> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Req {
            url: String,
            name: Option<String>,
            id: Option<String>,
        }
        let req: Req = serde_json::from_value(input)?;
        let clean_url = req.url.trim();
        let parsed = Url::parse(clean_url).map_err(|_| DesktopError::Plugin {
            code: "invalid_url".into(),
            message: "请输入有效的 http:// 或 https:// Clash 订阅链接".into(),
        })?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(DesktopError::Plugin {
                code: "invalid_url".into(),
                message: "订阅链接仅支持 http:// 或 https://".into(),
            });
        }

        let running_port = {
            let guard = self.inner.lock().await;
            guard.running.as_ref().map(|c| c.app_global_port)
        };

        let raw_body = fetch_subscription_text(clean_url, running_port).await?;
        let yaml = normalize_subscription_body(&raw_body)?;
        let node_count = count_yaml_proxies(&yaml);
        let fallback_name = parsed
            .host_str()
            .map_or_else(|| "Clash 订阅".to_owned(), str::to_owned);
        let profile_name = req
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or(fallback_name, str::to_owned);

        let profile_id = req
            .id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("sub_{}", Uuid::new_v4().simple()));
        let profile = StoredProxyProfile {
            id: profile_id.clone(),
            name: profile_name,
            url: clean_url.to_owned(),
            yaml,
            updated_at: now_unix_ms(),
            node_count,
        };

        {
            let mut guard = self.inner.lock().await;
            if let Some(existing) = guard.profiles.iter_mut().find(|p| p.id == profile.id) {
                *existing = profile.clone();
            } else {
                guard.profiles.insert(0, profile.clone());
            }
            if guard.routing.active_profile_id.is_none() {
                guard.routing.active_profile_id = Some(profile.id.clone());
                save_routing(&self.storage, &guard.routing);
            }
            save_profiles(&self.storage, &guard.profiles);
        }

        self.emit_changed(app).await;
        Ok(json!({
            "profile": ProxyProfileSummary {
                id: profile.id,
                name: profile.name,
                url: profile.url,
                updated_at: profile.updated_at,
                node_count: profile.node_count,
            },
            "status": self.build_status_value().await,
        }))
    }

    async fn cmd_import_yaml(&self, app: &AppHandle, input: Value) -> DesktopResult<Value> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Req {
            name: Option<String>,
            yaml: String,
            id: Option<String>,
        }
        let req: Req = serde_json::from_value(input)?;
        let yaml = normalize_subscription_body(&req.yaml)?;
        let node_count = count_yaml_proxies(&yaml);
        let name = req
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("本地配置")
            .to_owned();
        let profile = StoredProxyProfile {
            id: req
                .id
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("sub_{}", Uuid::new_v4().simple())),
            name,
            url: String::new(),
            yaml,
            updated_at: now_unix_ms(),
            node_count,
        };
        {
            let mut guard = self.inner.lock().await;
            if let Some(existing) = guard.profiles.iter_mut().find(|p| p.id == profile.id) {
                *existing = profile.clone();
            } else {
                guard.profiles.insert(0, profile.clone());
            }
            if guard.routing.active_profile_id.is_none() {
                guard.routing.active_profile_id = Some(profile.id.clone());
                save_routing(&self.storage, &guard.routing);
            }
            save_profiles(&self.storage, &guard.profiles);
        }
        self.emit_changed(app).await;
        Ok(json!({
            "profile": ProxyProfileSummary {
                id: profile.id,
                name: profile.name,
                url: profile.url,
                updated_at: profile.updated_at,
                node_count: profile.node_count,
            },
            "status": self.build_status_value().await,
        }))
    }

    async fn cmd_delete_subscription(&self, app: &AppHandle, input: Value) -> DesktopResult<Value> {
        #[derive(Deserialize)]
        struct Req {
            id: String,
        }
        let req: Req = serde_json::from_value(input)?;
        let mut need_stop = false;
        {
            let mut guard = self.inner.lock().await;
            guard.profiles.retain(|p| p.id != req.id);
            if guard.routing.active_profile_id.as_deref() == Some(req.id.as_str()) {
                guard.routing.active_profile_id = guard.profiles.first().map(|p| p.id.clone());
                save_routing(&self.storage, &guard.routing);
            }
            if guard
                .running
                .as_ref()
                .is_some_and(|c| c.profile_id == req.id)
            {
                need_stop = true;
            }
            save_profiles(&self.storage, &guard.profiles);
        }
        if need_stop {
            let _ = self.cmd_stop(app).await;
        } else {
            self.emit_changed(app).await;
        }
        Ok(self.build_status_value().await)
    }

    async fn cmd_start(&self, app: &AppHandle, input: Value) -> DesktopResult<Value> {
        #[derive(Deserialize, Default)]
        #[serde(rename_all = "camelCase")]
        struct Req {
            profile_id: Option<String>,
        }
        let req: Req = serde_json::from_value(input).unwrap_or_default();

        let (bin_path, profile, proxy_mode) = {
            let mut guard = self.inner.lock().await;
            Self::reap_exited_core_locked(&mut guard, &self.storage);

            let chosen_id = req
                .profile_id
                .or_else(|| guard.routing.active_profile_id.clone())
                .or_else(|| guard.profiles.first().map(|p| p.id.clone()))
                .ok_or_else(|| DesktopError::Plugin {
                    code: "no_profile".into(),
                    message: "请先添加 Clash 订阅链接或导入 YAML 配置".into(),
                })?;
            let profile = guard
                .profiles
                .iter()
                .find(|p| p.id == chosen_id)
                .cloned()
                .ok_or_else(|| DesktopError::Plugin {
                    code: "profile_not_found".into(),
                    message: "未找到选中的订阅配置".into(),
                })?;

            let bin_path = resolve_binary_path(guard.routing.custom_binary_path.as_deref());
            if !bin_path.is_file() {
                return Err(DesktopError::Plugin {
                    code: "core_missing".into(),
                    message: "尚未安装代理核心（mihomo），请先点击「一键下载内核」".into(),
                });
            }

            // Tear down any previous running instance cleanly before starting a fresh one.
            guard.origin_relays.clear();
            guard.turn_bridges.clear();
            if let Some(mut prev) = guard.running.take() {
                let _ = prev.child.start_kill();
                let _ = tokio::time::timeout(Duration::from_secs(2), prev.child.wait()).await;
            }
            guard.routing.active_profile_id = Some(profile.id.clone());
            guard.last_error = None;
            let mode = normalize_proxy_mode(&guard.routing.proxy_mode).to_owned();
            save_routing(&self.storage, &guard.routing);
            (bin_path, profile, mode)
        };

        let mixed_port = pick_free_loopback_port().await?;
        let app_global_port = pick_free_loopback_port().await?;
        let ctrl_port = pick_free_loopback_port().await?;
        let secret = generate_random_secret();
        let runtime_yaml = sanitize_clash_yaml(
            &profile.yaml,
            mixed_port,
            app_global_port,
            ctrl_port,
            &secret,
            &proxy_mode,
        );
        let core_dir = default_core_dir();
        let config_path = core_dir.join("runtime.yaml");
        tokio::fs::create_dir_all(&core_dir).await?;
        tokio::fs::write(&config_path, runtime_yaml.as_bytes()).await?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&bin_path, std::fs::Permissions::from_mode(0o755));
        }

        let mut cmd = Command::new(&bin_path);
        cmd.arg("-d")
            .arg(&core_dir)
            .arg("-f")
            .arg(&config_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(target_os = "windows")]
        {
            cmd.creation_flags(0x0800_0000);
        }

        let mut child = cmd.spawn().map_err(|err| DesktopError::Plugin {
            code: "spawn_failed".into(),
            message: format!("启动代理核心失败：{err}"),
        })?;

        let core_version = match wait_for_controller_ready(ctrl_port, &secret, &mut child).await {
            Ok(ver) => {
                // Drain child stdout/stderr in background so pipe buffers never backpressure mihomo.
                if let Some(mut out) = child.stdout.take() {
                    tokio::spawn(async move {
                        let _ = tokio::io::copy(&mut out, &mut tokio::io::sink()).await;
                    });
                }
                if let Some(mut err) = child.stderr.take() {
                    tokio::spawn(async move {
                        let _ = tokio::io::copy(&mut err, &mut tokio::io::sink()).await;
                    });
                }
                ver
            }
            Err(err_msg) => {
                let _ = child.start_kill();
                let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
                let mut guard = self.inner.lock().await;
                guard.last_error = Some(err_msg.clone());
                pigu_providers::proxy::set_app_http_proxy(None);
                drop(guard);
                let _ = self.sync_system_proxy().await;
                self.emit_changed(app).await;
                return Err(DesktopError::Plugin {
                    code: "core_start_failed".into(),
                    message: err_msg,
                });
            }
        };

        // Always point `GLOBAL` to a real proxy group/node so the forced-global app listener
        // (used by Pigu AI and opted-in plugins) never falls through to `DIRECT`.
        ensure_global_proxy_selected(ctrl_port, &secret).await;

        info!(
            mixed_port,
            app_global_port,
            ctrl_port,
            mode = %proxy_mode,
            profile = %profile.name,
            version = %core_version,
            "managed pigu proxy core started"
        );

        let (traffic_tx, traffic_rx) = oneshot::channel::<()>();
        spawn_traffic_monitor(app.clone(), ctrl_port, secret.clone(), traffic_rx);

        {
            let mut guard = self.inner.lock().await;
            guard.running = Some(RunningCore {
                child,
                mixed_port,
                app_global_port,
                controller_port: ctrl_port,
                controller_secret: secret,
                profile_id: profile.id,
                core_version,
                traffic_shutdown: Some(traffic_tx),
            });
            guard.last_error = None;
            Self::sync_ai_proxy_locked(&guard);
        }

        if let Err(err) = self.sync_system_proxy().await {
            warn!("failed applying OS system proxy on start: {err}");
            let mut guard = self.inner.lock().await;
            guard.last_error = Some(err.to_string());
        }

        self.emit_changed(app).await;
        Ok(self.build_status_value().await)
    }

    async fn cmd_stop(&self, app: &AppHandle) -> DesktopResult<Value> {
        {
            let mut guard = self.inner.lock().await;
            guard.origin_relays.clear();
            guard.turn_bridges.clear();
            if let Some(mut core) = guard.running.take() {
                info!("stopping managed pigu proxy core");
                if let Some(tx) = core.traffic_shutdown.take() {
                    let _ = tx.send(());
                }
                let _ = core.child.start_kill();
                let _ = tokio::time::timeout(Duration::from_secs(2), core.child.wait()).await;
            }
            pigu_providers::proxy::set_app_http_proxy(None);
        }
        let _ = self.sync_system_proxy().await;
        emit_traffic_sample(app, 0, 0, 0, 0);
        self.emit_changed(app).await;
        Ok(self.build_status_value().await)
    }

    async fn cmd_set_routing(&self, app: &AppHandle, input: Value) -> DesktopResult<Value> {
        #[derive(Deserialize, Default)]
        #[serde(rename_all = "camelCase")]
        struct Req {
            apply_to_system: Option<bool>,
            proxy_mode: Option<String>,
            apply_to_desktop_ai: Option<bool>,
            enabled_plugins: Option<Vec<String>>,
            auto_start: Option<bool>,
        }
        let req: Req = serde_json::from_value(input)?;
        let (prev_apply_to_system, prev_proxy_mode, running_ctrl, next_mode) = {
            let mut guard = self.inner.lock().await;
            let prev_sys = guard.routing.apply_to_system;
            let prev_mode = guard.routing.proxy_mode.clone();
            if let Some(v) = req.apply_to_system {
                guard.routing.apply_to_system = v;
            }
            let mut mode_to_apply: Option<String> = None;
            if let Some(raw_mode) = req.proxy_mode {
                let normalized = normalize_proxy_mode(&raw_mode).to_owned();
                if normalized != guard.routing.proxy_mode {
                    guard.routing.proxy_mode.clone_from(&normalized);
                    mode_to_apply = Some(normalized);
                }
            }
            if let Some(v) = req.apply_to_desktop_ai {
                guard.routing.apply_to_desktop_ai = v;
            }
            if let Some(list) = req.enabled_plugins {
                let mut clean: Vec<String> = Vec::new();
                for id in list {
                    let trimmed = id.trim();
                    if !trimmed.is_empty()
                        && trimmed != "pigu-clash"
                        && !clean.iter().any(|x| x == trimmed)
                    {
                        clean.push(trimmed.to_owned());
                    }
                }
                guard.routing.enabled_plugins = clean;
            }
            if let Some(v) = req.auto_start {
                guard.routing.auto_start = v;
            }
            save_routing(&self.storage, &guard.routing);
            Self::sync_ai_proxy_locked(&guard);
            let ctrl = guard
                .running
                .as_ref()
                .map(|c| (c.controller_port, c.controller_secret.clone()));
            (prev_sys, prev_mode, ctrl, mode_to_apply)
        };

        if let (Some((ctrl_port, secret)), Some(mode)) = (running_ctrl, next_mode)
            && let Err(err) = apply_core_proxy_mode(ctrl_port, &secret, &mode).await
        {
            let mut guard = self.inner.lock().await;
            guard.routing.proxy_mode = prev_proxy_mode;
            guard.last_error = Some(err.to_string());
            save_routing(&self.storage, &guard.routing);
            drop(guard);
            self.emit_changed(app).await;
            return Err(err);
        }

        if let Err(err) = self.sync_system_proxy().await {
            let mut guard = self.inner.lock().await;
            guard.routing.apply_to_system = prev_apply_to_system;
            guard.last_error = Some(err.to_string());
            save_routing(&self.storage, &guard.routing);
            drop(guard);
            self.emit_changed(app).await;
            return Err(err);
        }

        self.emit_changed(app).await;
        Ok(self.build_status_value().await)
    }

    async fn controller_info(&self) -> DesktopResult<(u16, String)> {
        let mut guard = self.inner.lock().await;
        Self::reap_exited_core_locked(&mut guard, &self.storage);
        guard
            .running
            .as_ref()
            .map(|c| (c.controller_port, c.controller_secret.clone()))
            .ok_or_else(|| DesktopError::Plugin {
                code: "not_running".into(),
                message: "代理核心未启动".into(),
            })
    }

    async fn cmd_list_proxies(&self) -> DesktopResult<Value> {
        let (ctrl_port, secret) = self.controller_info().await?;
        let client = build_loopback_client()?;
        let resp = client
            .get(format!("http://127.0.0.1:{ctrl_port}/proxies"))
            .bearer_auth(&secret)
            .send()
            .await
            .map_err(|e| DesktopError::Plugin {
                code: "controller_error".into(),
                message: format!("读取节点列表失败：{e}"),
            })?;
        let body: Value = resp.json().await.map_err(|e| DesktopError::Plugin {
            code: "controller_error".into(),
            message: format!("解析节点列表失败：{e}"),
        })?;
        Ok(body)
    }

    async fn cmd_select_proxy(&self, app: &AppHandle, input: Value) -> DesktopResult<Value> {
        #[derive(Deserialize)]
        struct Req {
            group: String,
            name: String,
        }
        let req: Req = serde_json::from_value(input)?;
        let (ctrl_port, secret) = self.controller_info().await?;
        let client = build_loopback_client()?;
        let encoded_group =
            url::form_urlencoded::byte_serialize(req.group.as_bytes()).collect::<String>();
        let resp = client
            .put(format!(
                "http://127.0.0.1:{ctrl_port}/proxies/{encoded_group}"
            ))
            .bearer_auth(&secret)
            .json(&json!({ "name": req.name }))
            .send()
            .await
            .map_err(|e| DesktopError::Plugin {
                code: "controller_error".into(),
                message: format!("切换节点失败：{e}"),
            })?;
        if !resp.status().is_success() {
            let txt = resp.text().await.unwrap_or_default();
            return Err(DesktopError::Plugin {
                code: "controller_error".into(),
                message: format!("切换节点被拒绝：{txt}"),
            });
        }
        // Keep `GLOBAL` synced with the chosen proxy node so the forced-global app listener
        // (Pigu AI / Pigu Work) and global system mode always follow the user's selected node.
        if req.group != "GLOBAL" && !is_builtin_direct_or_reject(&req.name) {
            let global_url = format!("http://127.0.0.1:{ctrl_port}/proxies/GLOBAL");
            let synced_node = client
                .put(&global_url)
                .bearer_auth(&secret)
                .json(&json!({ "name": req.name }))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success());
            if !synced_node {
                let _ = client
                    .put(&global_url)
                    .bearer_auth(&secret)
                    .json(&json!({ "name": req.group }))
                    .send()
                    .await;
            }
        }
        self.emit_changed(app).await;
        Ok(json!({ "ok": true, "group": req.group, "name": req.name }))
    }

    async fn cmd_test_delay(&self, input: Value) -> DesktopResult<Value> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Req {
            name: String,
            url: Option<String>,
            timeout_ms: Option<u64>,
        }
        let req: Req = serde_json::from_value(input)?;
        let (ctrl_port, secret) = self.controller_info().await?;
        let timeout_ms = req.timeout_ms.unwrap_or(5000).clamp(1000, 15_000);
        let test_url = req
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
            .unwrap_or("https://www.gstatic.com/generate_204");
        let client = build_loopback_client()?;
        let encoded_name =
            url::form_urlencoded::byte_serialize(req.name.as_bytes()).collect::<String>();
        let resp = client
            .get(format!(
                "http://127.0.0.1:{ctrl_port}/proxies/{encoded_name}/delay"
            ))
            .query(&[
                ("timeout", timeout_ms.to_string()),
                ("url", test_url.to_owned()),
            ])
            .bearer_auth(&secret)
            .timeout(Duration::from_millis(timeout_ms + 1500))
            .send()
            .await;

        match resp {
            Ok(r) if r.status().is_success() => {
                let parsed: Value = r.json().await.unwrap_or_else(|_| json!({}));
                let delay = parsed.get("delay").and_then(Value::as_u64);
                Ok(json!({ "name": req.name, "delayMs": delay }))
            }
            Ok(r) => {
                let err_txt = r.text().await.unwrap_or_else(|_| "timeout".to_owned());
                Ok(json!({ "name": req.name, "delayMs": Value::Null, "error": err_txt }))
            }
            Err(err) => {
                Ok(json!({ "name": req.name, "delayMs": Value::Null, "error": err.to_string() }))
            }
        }
    }

    /// Resolves scoped loopback endpoints (`origin` HTTP/WS relay + optional TCP→TLS TURN bridge)
    /// for a requesting plugin when the proxy core is running AND that plugin is opted in.
    async fn cmd_resolve(&self, input: Value) -> DesktopResult<Value> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Req {
            plugin_id: String,
            origin: String,
            turn_target: Option<String>,
        }
        let req: Req = serde_json::from_value(input)?;
        let clean_origin = req.origin.trim().trim_end_matches('/').to_owned();
        let parsed_origin = Url::parse(&clean_origin).map_err(|_| DesktopError::Plugin {
            code: "invalid_origin".into(),
            message: format!("invalid origin URL: {clean_origin}"),
        })?;
        if !matches!(parsed_origin.scheme(), "http" | "https") {
            return Err(DesktopError::Plugin {
                code: "invalid_origin".into(),
                message: "only http:// and https:// origins are supported".into(),
            });
        }

        let (mixed_port, existing_relay, existing_turn) = {
            let mut guard = self.inner.lock().await;
            Self::reap_exited_core_locked(&mut guard, &self.storage);
            let is_opted_in = guard
                .routing
                .enabled_plugins
                .iter()
                .any(|id| id == req.plugin_id.trim());
            let Some(core) = &guard.running else {
                return Ok(json!({
                    "active": false,
                    "origin": clean_origin,
                    "turnUrl": Value::Null,
                    "proxyUrl": Value::Null,
                }));
            };
            if !is_opted_in {
                return Ok(json!({
                    "active": false,
                    "origin": clean_origin,
                    "turnUrl": Value::Null,
                    "proxyUrl": Value::Null,
                }));
            }
            let mp = core.app_global_port;
            let relay_origin = guard
                .origin_relays
                .get(&(clean_origin.clone(), mp))
                .map(|r| r.origin.clone());
            let turn_url = req
                .turn_target
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|t| guard.turn_bridges.get(&(t.to_owned(), mp)))
                .map(|b| b.turn_url.clone());
            (mp, relay_origin, turn_url)
        };

        let relay_origin = if let Some(existing) = existing_relay {
            existing
        } else {
            let handle = spawn_proxied_origin_relay(&clean_origin, mixed_port).await?;
            let origin_str = handle.origin.clone();
            let mut guard = self.inner.lock().await;
            guard
                .origin_relays
                .entry((clean_origin.clone(), mixed_port))
                .or_insert(handle);
            origin_str
        };

        let turn_url = if let Some(target_raw) = req
            .turn_target
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(existing) = existing_turn {
                Some(existing)
            } else {
                let (turn_host, turn_port) = parse_host_port(target_raw, 5349)?;
                let handle = spawn_proxied_turn_bridge(&turn_host, turn_port, mixed_port).await?;
                let url_str = handle.turn_url.clone();
                let mut guard = self.inner.lock().await;
                guard
                    .turn_bridges
                    .entry((target_raw.to_owned(), mixed_port))
                    .or_insert(handle);
                Some(url_str)
            }
        } else {
            None
        };

        Ok(json!({
            "active": true,
            "origin": relay_origin,
            "turnUrl": turn_url,
            "proxyUrl": format!("http://127.0.0.1:{mixed_port}"),
        }))
    }
}

/* =========================== Scoped HTTP + WebSocket Loopback Relay =========================== */

#[derive(Clone)]
struct ProxiedRelayState {
    target_origin: String,
    target_host: String,
    target_port: u16,
    target_tls: bool,
    mixed_port: u16,
    http_client: reqwest::Client,
    tls_connector: TlsConnector,
}

async fn spawn_proxied_origin_relay(
    target_origin: &str,
    mixed_port: u16,
) -> DesktopResult<RelayHandle> {
    let parsed = Url::parse(target_origin).map_err(|err| DesktopError::Plugin {
        code: "invalid_origin".into(),
        message: format!("invalid origin: {err}"),
    })?;
    let target_tls = parsed.scheme() == "https";
    let target_host = parsed
        .host_str()
        .ok_or_else(|| DesktopError::Plugin {
            code: "invalid_origin".into(),
            message: "origin missing hostname".into(),
        })?
        .to_owned();
    let target_port = parsed
        .port_or_known_default()
        .unwrap_or(if target_tls { 443 } else { 80 });

    let proxy = reqwest::Proxy::all(format!("http://127.0.0.1:{mixed_port}")).map_err(|err| {
        DesktopError::Plugin {
            code: "proxy_error".into(),
            message: format!("failed building scoped proxy client: {err}"),
        }
    })?;
    let http_client = reqwest::Client::builder()
        .proxy(proxy)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(20))
        .build()
        .map_err(|err| DesktopError::Plugin {
            code: "proxy_error".into(),
            message: format!("failed creating scoped HTTP client: {err}"),
        })?;

    let state = ProxiedRelayState {
        target_origin: target_origin.trim_end_matches('/').to_owned(),
        target_host,
        target_port,
        target_tls,
        mixed_port,
        http_client,
        tls_connector: build_rustls_connector()?,
    };

    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    let origin = format!("http://127.0.0.1:{port}");

    let app = Router::new()
        .fallback(relay_request_handler)
        .with_state(state)
        .layer(middleware::from_fn(relay_cors_middleware));

    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let server = axum::serve(listener, app).with_graceful_shutdown(async {
            let _ = shutdown_rx.await;
        });
        if let Err(err) = server.await {
            warn!("proxied origin relay exited: {err}");
        }
    });

    Ok(RelayHandle {
        origin,
        shutdown_tx: Some(shutdown_tx),
    })
}

async fn relay_cors_middleware(req: Request, next: Next) -> Response {
    let req_origin = req
        .headers()
        .get(ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let req_headers = req
        .headers()
        .get(ACCESS_CONTROL_REQUEST_HEADERS)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    if req.method() == Method::OPTIONS {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        apply_relay_cors(
            resp.headers_mut(),
            req_origin.as_deref(),
            req_headers.as_deref(),
        );
        return resp;
    }

    let mut resp = next.run(req).await;
    if resp.status() != StatusCode::SWITCHING_PROTOCOLS {
        apply_relay_cors(
            resp.headers_mut(),
            req_origin.as_deref(),
            req_headers.as_deref(),
        );
    }
    resp
}

fn apply_relay_cors(headers: &mut HeaderMap, req_origin: Option<&str>, req_headers: Option<&str>) {
    let allow_origin = req_origin
        .and_then(|o| HeaderValue::from_str(o).ok())
        .unwrap_or_else(|| HeaderValue::from_static("*"));
    headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, allow_origin);
    headers.insert(
        ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, OPTIONS"),
    );
    let allow_hdrs = req_headers
        .and_then(|h| HeaderValue::from_str(h).ok())
        .unwrap_or_else(|| HeaderValue::from_static("Authorization, Content-Type"));
    headers.insert(ACCESS_CONTROL_ALLOW_HEADERS, allow_hdrs);
    if req_origin.is_some() {
        headers.insert(
            ACCESS_CONTROL_ALLOW_CREDENTIALS,
            HeaderValue::from_static("true"),
        );
    }
}

async fn relay_request_handler(State(state): State<ProxiedRelayState>, req: Request) -> Response {
    let is_ws = req
        .headers()
        .get(UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));

    if is_ws {
        return handle_proxied_ws(state, req).await;
    }

    let path_and_query = req
        .uri()
        .path_and_query()
        .map_or("/", axum::http::uri::PathAndQuery::as_str);
    let target_url = format!("{}{}", state.target_origin, path_and_query);
    let method = req.method().clone();
    let incoming_headers = req.headers().clone();

    let body_bytes = match axum::body::to_bytes(req.into_body(), 16 * 1024 * 1024).await {
        Ok(b) => b,
        Err(err) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("request body read failed: {err}"),
            )
                .into_response();
        }
    };

    let mut builder = state.http_client.request(method, &target_url);
    for (name, val) in &incoming_headers {
        let lower = name.as_str();
        if matches!(
            lower,
            "host"
                | "connection"
                | "keep-alive"
                | "proxy-connection"
                | "transfer-encoding"
                | "content-length"
                | "origin"
                | "referer"
        ) {
            continue;
        }
        builder = builder.header(name, val);
    }
    // Forward trusted origin matching the upstream target so CORS/Origin checks succeed cleanly.
    if let Ok(origin_val) = HeaderValue::from_str(&state.target_origin) {
        builder = builder.header(ORIGIN, origin_val);
    }
    if !body_bytes.is_empty() {
        builder = builder.body(body_bytes);
    }

    let upstream_resp = match builder.send().await {
        Ok(r) => r,
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("proxied upstream error: {err}"),
            )
                .into_response();
        }
    };

    let status = upstream_resp.status();
    let mut out_headers = HeaderMap::new();
    for (name, val) in upstream_resp.headers() {
        let lower = name.as_str();
        if matches!(
            lower,
            "connection"
                | "transfer-encoding"
                | "keep-alive"
                | "access-control-allow-origin"
                | "access-control-allow-credentials"
                | "access-control-allow-methods"
                | "access-control-allow-headers"
        ) {
            continue;
        }
        if let Ok(hn) = HeaderName::from_bytes(name.as_str().as_bytes()) {
            out_headers.append(hn, val.clone());
        }
    }

    let stream = upstream_resp.bytes_stream();
    let mut response = Response::new(Body::from_stream(stream));
    *response.status_mut() = status;
    *response.headers_mut() = out_headers;
    response
}

enum ProxyStream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for ProxyStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for ProxyStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

async fn handle_proxied_ws(state: ProxiedRelayState, req: Request) -> Response {
    let path_and_query = req
        .uri()
        .path_and_query()
        .map_or("/", axum::http::uri::PathAndQuery::as_str)
        .to_owned();
    let auth_hdr = req.headers().get(AUTHORIZATION).cloned();
    let user_agent = req.headers().get(USER_AGENT).cloned();
    let accept_lang = req.headers().get(ACCEPT_LANGUAGE).cloned();
    let proto_hdr = req
        .headers()
        .get("sec-websocket-protocol")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    let (mut parts, _body) = req.into_parts();
    let ws = match WebSocketUpgrade::from_request_parts(&mut parts, &()).await {
        Ok(u) => u,
        Err(err) => return err.into_response(),
    };

    let ws = if let Some(ref proto) = proto_hdr {
        let first = proto.split(',').next().map_or("", str::trim);
        if first.is_empty() {
            ws
        } else {
            ws.protocols([first.to_owned()])
        }
    } else {
        ws
    };

    ws.on_upgrade(move |client_ws| async move {
        if let Err(err) = bridge_proxied_ws(
            client_ws,
            state,
            &path_and_query,
            auth_hdr,
            user_agent,
            accept_lang,
            proto_hdr,
        )
        .await
        {
            warn!("proxied websocket bridge ended: {err}");
        }
    })
}

async fn bridge_proxied_ws(
    client_ws: WebSocket,
    state: ProxiedRelayState,
    path_and_query: &str,
    auth_hdr: Option<HeaderValue>,
    user_agent: Option<HeaderValue>,
    accept_lang: Option<HeaderValue>,
    proto_hdr: Option<String>,
) -> DesktopResult<()> {
    let tunnel = dial_http_connect(state.mixed_port, &state.target_host, state.target_port).await?;
    let stream = if state.target_tls {
        let server_name =
            ServerName::try_from(state.target_host.clone()).map_err(|_| DesktopError::Plugin {
                code: "tls_error".into(),
                message: format!("invalid TLS hostname: {}", state.target_host),
            })?;
        let tls = state
            .tls_connector
            .connect(server_name, tunnel)
            .await
            .map_err(|e| DesktopError::Plugin {
                code: "tls_error".into(),
                message: format!("proxied WS TLS handshake failed: {e}"),
            })?;
        ProxyStream::Tls(Box::new(tls))
    } else {
        ProxyStream::Plain(tunnel)
    };

    let ws_scheme = if state.target_tls { "wss" } else { "ws" };
    let default_port = if state.target_tls { 443 } else { 80 };
    let host_port = if state.target_port == default_port {
        state.target_host.clone()
    } else {
        format!("{}:{}", state.target_host, state.target_port)
    };
    let ws_url = format!("{ws_scheme}://{host_port}{path_and_query}");
    let mut ws_req = ws_url
        .into_client_request()
        .map_err(|e| DesktopError::Plugin {
            code: "ws_error".into(),
            message: format!("invalid WS request: {e}"),
        })?;
    if let Ok(origin_val) = HeaderValue::from_str(&state.target_origin) {
        ws_req.headers_mut().insert(ORIGIN, origin_val);
    }
    if let Some(v) = auth_hdr {
        ws_req.headers_mut().insert(AUTHORIZATION, v);
    }
    if let Some(v) = user_agent {
        ws_req.headers_mut().insert(USER_AGENT, v);
    }
    if let Some(v) = accept_lang {
        ws_req.headers_mut().insert(ACCEPT_LANGUAGE, v);
    }
    if let Some(proto) = proto_hdr
        && let Ok(v) = HeaderValue::from_str(&proto)
    {
        ws_req.headers_mut().insert("sec-websocket-protocol", v);
    }

    let mut ws_cfg = WebSocketConfig::default();
    ws_cfg.max_message_size = Some(16 * 1024 * 1024);
    ws_cfg.max_frame_size = Some(16 * 1024 * 1024);

    let (upstream_ws, _resp) =
        tokio_tungstenite::client_async_with_config(ws_req, stream, Some(ws_cfg))
            .await
            .map_err(|e| DesktopError::Plugin {
                code: "ws_error".into(),
                message: format!("proxied WS handshake failed: {e}"),
            })?;

    let (mut client_tx, mut client_rx) = client_ws.split();
    let (mut up_tx, mut up_rx) = upstream_ws.split();

    let c_to_u = async {
        while let Some(Ok(msg)) = client_rx.next().await {
            let mapped = match msg {
                AxumWsMessage::Text(t) => TungMessage::Text(t.as_str().into()),
                AxumWsMessage::Binary(b) => TungMessage::Binary(b),
                AxumWsMessage::Ping(p) => TungMessage::Ping(p),
                AxumWsMessage::Pong(p) => TungMessage::Pong(p),
                AxumWsMessage::Close(frame) => TungMessage::Close(frame.map(|f| {
                    tokio_tungstenite::tungstenite::protocol::CloseFrame {
                        code: f.code.into(),
                        reason: f.reason.as_str().into(),
                    }
                })),
            };
            if up_tx.send(mapped).await.is_err() {
                break;
            }
        }
    };

    let u_to_c = async {
        while let Some(Ok(msg)) = up_rx.next().await {
            let mapped = match msg {
                TungMessage::Text(t) => AxumWsMessage::Text(t.as_str().into()),
                TungMessage::Binary(b) => AxumWsMessage::Binary(b),
                TungMessage::Ping(p) => AxumWsMessage::Ping(p),
                TungMessage::Pong(p) => AxumWsMessage::Pong(p),
                TungMessage::Close(frame) => AxumWsMessage::Close(frame.map(|f| CloseFrame {
                    code: f.code.into(),
                    reason: f.reason.as_str().into(),
                })),
                TungMessage::Frame(_) => continue,
            };
            if client_tx.send(mapped).await.is_err() {
                break;
            }
        }
    };

    tokio::select! {
        () = c_to_u => {}
        () = u_to_c => {}
    }
    Ok(())
}

/* =========================== Scoped TCP -> TLS-over-Proxy TURN Bridge =========================== */

async fn spawn_proxied_turn_bridge(
    turn_host: &str,
    turn_port: u16,
    mixed_port: u16,
) -> DesktopResult<TurnBridgeHandle> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let local_port = listener.local_addr()?.port();
    let turn_url = format!("turn:127.0.0.1:{local_port}?transport=tcp");
    let host_owned = turn_host.to_owned();
    let tls_connector = build_rustls_connector()?;

    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                accepted = listener.accept() => {
                    let Ok((mut local_tcp, _addr)) = accepted else {
                        break;
                    };
                    let host = host_owned.clone();
                    let connector = tls_connector.clone();
                    tokio::spawn(async move {
                        let _ = local_tcp.set_nodelay(true);
                        let Ok(tunnel) = dial_http_connect(mixed_port, &host, turn_port).await else {
                            return;
                        };
                        let Ok(server_name) = ServerName::try_from(host) else {
                            return;
                        };
                        let Ok(mut upstream_tls) = connector.connect(server_name, tunnel).await else {
                            return;
                        };
                        let _ = tokio::io::copy_bidirectional(&mut local_tcp, &mut upstream_tls).await;
                    });
                }
            }
        }
    });

    Ok(TurnBridgeHandle {
        turn_url,
        shutdown_tx: Some(shutdown_tx),
    })
}

async fn dial_http_connect(
    mixed_port: u16,
    target_host: &str,
    target_port: u16,
) -> DesktopResult<TcpStream> {
    let mut stream = tokio::time::timeout(
        Duration::from_secs(15),
        TcpStream::connect(("127.0.0.1", mixed_port)),
    )
    .await
    .map_err(|_| DesktopError::Plugin {
        code: "proxy_timeout".into(),
        message: "连接本机代理核心超时".into(),
    })?
    .map_err(|e| DesktopError::Plugin {
        code: "proxy_connect".into(),
        message: format!("无法连接本机代理核心：{e}"),
    })?;
    let _ = stream.set_nodelay(true);

    let connect_req = format!(
        "CONNECT {target_host}:{target_port} HTTP/1.1\r\nHost: {target_host}:{target_port}\r\n\r\n"
    );
    stream.write_all(connect_req.as_bytes()).await?;

    let mut buf = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    while buf.len() < 4096 {
        let n = tokio::time::timeout(Duration::from_secs(15), stream.read(&mut byte))
            .await
            .map_err(|_| DesktopError::Plugin {
                code: "proxy_timeout".into(),
                message: "代理 CONNECT 握手超时".into(),
            })??;
        if n == 0 {
            return Err(DesktopError::Plugin {
                code: "proxy_eof".into(),
                message: "代理核心在 CONNECT 阶段断开了连接".into(),
            });
        }
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            break;
        }
    }

    let head = String::from_utf8_lossy(&buf);
    let status_line = head.lines().next().unwrap_or("");
    if !status_line.contains(" 200") {
        return Err(DesktopError::Plugin {
            code: "proxy_connect_rejected".into(),
            message: format!("代理拒绝隧道连接：{status_line}"),
        });
    }
    Ok(stream)
}

fn build_rustls_connector() -> DesktopResult<TlsConnector> {
    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    // Workspace pins rustls `ring` backend to avoid aws-lc-rs C/CMake build dependencies.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| DesktopError::Plugin {
            code: "tls_init".into(),
            message: format!("初始化 TLS 客户端失败：{e}"),
        })?
        .with_root_certificates(root_store)
        .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(config)))
}

/* =========================== Core Binary & Clash YAML Helpers =========================== */

fn default_core_dir() -> PathBuf {
    let base = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map_or_else(std::env::temp_dir, PathBuf::from);
    base.join(".config").join("pigu").join("proxy-core")
}

fn core_binary_filename() -> &'static str {
    if cfg!(target_os = "windows") {
        "mihomo.exe"
    } else {
        "mihomo"
    }
}

fn bundled_binary_candidates() -> Vec<PathBuf> {
    let mut names = Vec::new();
    let os_arch_name = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("mihomo-darwin-arm64"),
        ("macos", "x86_64") => Some("mihomo-darwin-amd64"),
        ("windows", "x86_64") => Some("mihomo-windows-amd64.exe"),
        ("windows", "aarch64") => Some("mihomo-windows-arm64.exe"),
        ("linux", "x86_64") => Some("mihomo-linux-amd64"),
        ("linux", "aarch64") => Some("mihomo-linux-arm64"),
        _ => None,
    };
    if let Some(n) = os_arch_name {
        names.push(n);
    }
    names.push(core_binary_filename());

    let mut paths = Vec::new();
    for root in crate::plugins::default_plugin_roots() {
        let bin_dir = root.join("pigu-clash").join("bin");
        for name in &names {
            paths.push(bin_dir.join(name));
        }
    }
    paths
}

fn resolve_binary_path(custom: Option<&str>) -> PathBuf {
    if let Some(raw) = custom.map(str::trim).filter(|s| !s.is_empty()) {
        let p = PathBuf::from(raw);
        if p.is_file() {
            return p;
        }
    }
    for candidate in bundled_binary_candidates() {
        if candidate.is_file() {
            return candidate;
        }
    }
    default_core_dir().join(core_binary_filename())
}

fn emit_traffic_sample(app: &AppHandle, up: u64, down: u64, total_up: u64, total_down: u64) {
    let _ = app.emit_to(
        "main",
        "desktop-event",
        json!({
            "_tag": "PluginEvent",
            "ipc": "desktop.netProxy",
            "name": "traffic",
            "data": {
                "up": up,
                "down": down,
                "totalUp": total_up,
                "totalDown": total_down,
            },
        }),
    );
}

fn spawn_traffic_monitor(
    app: AppHandle,
    controller_port: u16,
    secret: String,
    mut shutdown_rx: oneshot::Receiver<()>,
) {
    #[derive(Deserialize)]
    struct RawTraffic {
        #[serde(default)]
        up: u64,
        #[serde(default)]
        down: u64,
    }

    tokio::spawn(async move {
        let Ok(client) = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .build()
        else {
            return;
        };
        let url = format!("http://127.0.0.1:{controller_port}/traffic");
        let mut total_up: u64 = 0;
        let mut total_down: u64 = 0;

        loop {
            let resp = tokio::select! {
                _ = &mut shutdown_rx => break,
                res = client.get(&url).bearer_auth(&secret).send() => res,
            };
            let Ok(resp) = resp else {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    () = tokio::time::sleep(Duration::from_secs(2)) => continue,
                }
            };
            if !resp.status().is_success() {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    () = tokio::time::sleep(Duration::from_secs(2)) => continue,
                }
            }

            let mut stream = resp.bytes_stream();
            let mut buf: Vec<u8> = Vec::with_capacity(256);
            loop {
                let next_chunk = tokio::select! {
                    _ = &mut shutdown_rx => return,
                    item = stream.next() => item,
                };
                let Some(Ok(chunk)) = next_chunk else {
                    break;
                };
                buf.extend_from_slice(&chunk);
                if buf.len() > 16 * 1024 {
                    buf.clear();
                    continue;
                }
                while let Some(pos) = buf.iter().position(|b| *b == b'\n') {
                    let line: Vec<u8> = buf.drain(..=pos).collect();
                    if let Ok(sample) = serde_json::from_slice::<RawTraffic>(&line) {
                        total_up = total_up.saturating_add(sample.up);
                        total_down = total_down.saturating_add(sample.down);
                        emit_traffic_sample(&app, sample.up, sample.down, total_up, total_down);
                    }
                }
            }

            tokio::select! {
                _ = &mut shutdown_rx => break,
                () = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
        }
    });
}

fn build_core_download_urls(custom_url: Option<&str>) -> DesktopResult<Vec<String>> {
    if let Some(raw) = custom_url.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(vec![raw.to_owned()]);
    }
    let asset = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => format!("mihomo-darwin-arm64-{MIHOMO_PINNED_VERSION}.gz"),
        ("macos", "x86_64") => format!("mihomo-darwin-amd64-{MIHOMO_PINNED_VERSION}.gz"),
        ("windows", "x86_64") => format!("mihomo-windows-amd64-{MIHOMO_PINNED_VERSION}.zip"),
        ("windows", "aarch64") => format!("mihomo-windows-arm64-{MIHOMO_PINNED_VERSION}.zip"),
        ("linux", "x86_64") => format!("mihomo-linux-amd64-{MIHOMO_PINNED_VERSION}.gz"),
        ("linux", "aarch64") => format!("mihomo-linux-arm64-{MIHOMO_PINNED_VERSION}.gz"),
        (os, arch) => {
            return Err(DesktopError::Plugin {
                code: "unsupported_platform".into(),
                message: format!(
                    "暂不支持当前系统架构 ({os}/{arch}) 自动下载，可手动选择本地 mihomo 二进制"
                ),
            });
        }
    };
    let github_url = format!(
        "https://github.com/MetaCubeX/mihomo/releases/download/{MIHOMO_PINNED_VERSION}/{asset}"
    );
    Ok(vec![
        format!("https://ghfast.top/{github_url}"),
        format!("https://gh-proxy.com/{github_url}"),
        github_url,
    ])
}

async fn download_core_archive(urls: &[String]) -> DesktopResult<Vec<u8>> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| DesktopError::Plugin {
            code: "http_error".into(),
            message: format!("创建下载客户端失败：{e}"),
        })?;

    let mut last_err = String::from("下载失败");
    for url in urls {
        match client
            .get(url)
            .header(USER_AGENT, "PiguDesktop/1.2")
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                if let Some(len) = resp.content_length()
                    && usize::try_from(len).unwrap_or(usize::MAX) > MAX_CORE_ARCHIVE_BYTES
                {
                    "内核文件体积超出安全上限".clone_into(&mut last_err);
                    continue;
                }
                match resp.bytes().await {
                    Ok(bytes) if bytes.len() > 100_000 && bytes.len() <= MAX_CORE_ARCHIVE_BYTES => {
                        return Ok(bytes.to_vec());
                    }
                    Ok(_) => last_err = format!("下载内容异常（{url}）"),
                    Err(e) => last_err = format!("读取下载流失败：{e}"),
                }
            }
            Ok(resp) => last_err = format!("镜像返回 HTTP {}（{url}）", resp.status()),
            Err(e) => last_err = format!("连接镜像失败：{e}"),
        }
    }
    Err(DesktopError::Plugin {
        code: "download_failed".into(),
        message: format!(
            "自动下载代理核心失败（{last_err}），可填写自定义下载链接或选择本地 mihomo 文件"
        ),
    })
}

fn install_from_local_file(src: &Path, core_dir: &Path, target_bin: &Path) -> DesktopResult<()> {
    let bytes = std::fs::read(src)?;
    if bytes.is_empty() {
        return Err(DesktopError::Plugin {
            code: "invalid_binary".into(),
            message: "选择的内核文件为空".into(),
        });
    }
    extract_core_archive(&bytes, core_dir, target_bin)
}

fn extract_core_archive(bytes: &[u8], core_dir: &Path, target_bin: &Path) -> DesktopResult<()> {
    std::fs::create_dir_all(core_dir)?;
    let extracted: Vec<u8> = if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut decoder = GzDecoder::new(Cursor::new(bytes));
        let mut out = Vec::new();
        decoder.read_to_end(&mut out)?;
        out
    } else if bytes.starts_with(b"PK\x03\x04") {
        let mut archive =
            ZipArchive::new(Cursor::new(bytes)).map_err(|e| DesktopError::Plugin {
                code: "zip_error".into(),
                message: format!("解压 ZIP 内核失败：{e}"),
            })?;
        let mut found = None;
        for idx in 0..archive.len() {
            let mut file = archive.by_index(idx).map_err(|e| DesktopError::Plugin {
                code: "zip_error".into(),
                message: format!("读取 ZIP 条目失败：{e}"),
            })?;
            if file.is_dir() {
                continue;
            }
            let lower = file.name().to_ascii_lowercase();
            if Path::new(&lower)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
                || lower.contains("mihomo")
                || lower.contains("clash")
            {
                let mut out = Vec::new();
                file.read_to_end(&mut out)?;
                found = Some(out);
                break;
            }
        }
        found.ok_or_else(|| DesktopError::Plugin {
            code: "zip_error".into(),
            message: "压缩包内未找到 mihomo 可执行文件".into(),
        })?
    } else {
        bytes.to_vec()
    };

    if extracted.len() < 100_000 {
        return Err(DesktopError::Plugin {
            code: "invalid_binary".into(),
            message: "提取后的内核文件无效或已损坏".into(),
        });
    }

    let tmp = target_bin.with_extension("tmp");
    std::fs::write(&tmp, &extracted)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&tmp, target_bin)?;
    Ok(())
}

async fn probe_core_version(bin_path: &Path) -> Option<String> {
    let mut cmd = Command::new(bin_path);
    cmd.arg("-v").stdin(Stdio::null()).stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(0x0800_0000);
    }
    let output = tokio::time::timeout(Duration::from_secs(3), cmd.output())
        .await
        .ok()?
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let first = text.lines().next()?.trim();
    if first.is_empty() {
        None
    } else {
        Some(first.chars().take(80).collect())
    }
}

async fn fetch_subscription_text(
    url: &str,
    fallback_proxy_port: Option<u16>,
) -> DesktopResult<String> {
    let direct = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| DesktopError::Plugin {
            code: "http_error".into(),
            message: format!("创建订阅拉取客户端失败：{e}"),
        })?;

    let attempt = |client: &reqwest::Client| {
        client
            .get(url)
            .header(USER_AGENT, "clash-verge/v1.7.7")
            .header(CONTENT_ENCODING, "identity")
            .header(ACCEPT_ENCODING, "identity")
            .send()
    };

    let resp = match attempt(&direct).await {
        Ok(r) if r.status().is_success() => r,
        first_err => {
            if let Some(port) = fallback_proxy_port
                && let Ok(p) = reqwest::Proxy::all(format!("http://127.0.0.1:{port}"))
                && let Ok(proxied) = reqwest::Client::builder()
                    .proxy(p)
                    .connect_timeout(Duration::from_secs(15))
                    .timeout(Duration::from_secs(30))
                    .build()
                && let Ok(r) = attempt(&proxied).await
                && r.status().is_success()
            {
                r
            } else {
                let reason = match first_err {
                    Ok(r) => format!("HTTP {}", r.status()),
                    Err(e) => e.to_string(),
                };
                return Err(DesktopError::Plugin {
                    code: "sub_fetch_failed".into(),
                    message: format!("拉取订阅链接失败：{reason}"),
                });
            }
        }
    };

    let bytes = resp.bytes().await.map_err(|e| DesktopError::Plugin {
        code: "sub_read_failed".into(),
        message: format!("读取订阅内容失败：{e}"),
    })?;
    if bytes.len() > MAX_SUBSCRIPTION_BYTES {
        return Err(DesktopError::Plugin {
            code: "sub_too_large".into(),
            message: "订阅文件超过 4 MB 上限".into(),
        });
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn normalize_subscription_body(raw: &str) -> DesktopResult<String> {
    let trimmed = raw.trim().trim_start_matches('\u{feff}');
    if trimmed.is_empty() {
        return Err(DesktopError::Plugin {
            code: "empty_yaml".into(),
            message: "订阅返回内容为空".into(),
        });
    }
    let looks_like_yaml = trimmed.contains("proxies:")
        || trimmed.contains("proxy-groups:")
        || trimmed.contains("proxy-providers:");
    if looks_like_yaml {
        return Ok(trimmed.to_owned());
    }

    // Some subscription providers base64-encode the Clash YAML payload.
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(&compact) {
        let text = String::from_utf8_lossy(&decoded).into_owned();
        if text.contains("proxies:") || text.contains("proxy-groups:") {
            return Ok(text);
        }
    }

    Err(DesktopError::Plugin {
        code: "invalid_clash_yaml".into(),
        message: "该链接返回的不是 Clash YAML 订阅格式（缺少 proxies / proxy-groups），请在机场后台复制「Clash 订阅链接」".into(),
    })
}

/// Sanitizes any Clash YAML config so `mihomo` runs isolated on loopback ports with:
/// - `mixed-port` honoring `mode: rule` or `mode: global` (for optional OS system proxy),
/// - a dedicated `listeners` mixed port pinned to `proxy: GLOBAL` (for forced-global Pigu AI & plugins).
#[must_use]
pub(crate) fn sanitize_clash_yaml(
    raw_yaml: &str,
    mixed_port: u16,
    app_global_port: u16,
    controller_port: u16,
    secret: &str,
    mode: &str,
) -> String {
    const STRIP_SINGLE_KEYS: &[&str] = &[
        "port:",
        "socks-port:",
        "redir-port:",
        "tproxy-port:",
        "mixed-port:",
        "mode:",
        "external-controller:",
        "external-controller-tls:",
        "external-controller-unix:",
        "secret:",
        "allow-lan:",
        "bind-address:",
        "external-ui:",
        "log-level:",
    ];
    const STRIP_BLOCK_KEYS: &[&str] = &["tun:", "external-controller-cors:", "listeners:"];
    let clean_mode = normalize_proxy_mode(mode);

    let mut out = String::with_capacity(raw_yaml.len() + 384);
    let _ = write!(
        out,
        "mixed-port: {mixed_port}\nmode: {clean_mode}\nallow-lan: false\nbind-address: 127.0.0.1\nexternal-controller: 127.0.0.1:{controller_port}\nsecret: \"{secret}\"\nlog-level: warning\nlisteners:\n  - name: pigu-global\n    type: mixed\n    port: {app_global_port}\n    listen: 127.0.0.1\n    proxy: GLOBAL\n"
    );

    let mut skipping_block = false;
    for line in raw_yaml.lines() {
        let trimmed_start = line.trim_start();
        let indent = line.len().saturating_sub(trimmed_start.len());

        if skipping_block {
            if indent > 0
                || trimmed_start.is_empty()
                || trimmed_start.starts_with('#')
                || trimmed_start.starts_with("- ")
                || trimmed_start == "-"
            {
                continue;
            }
            skipping_block = false;
        }

        if indent == 0 {
            if STRIP_BLOCK_KEYS
                .iter()
                .any(|prefix| trimmed_start.starts_with(prefix))
            {
                skipping_block = true;
                continue;
            }
            if STRIP_SINGLE_KEYS
                .iter()
                .any(|prefix| trimmed_start.starts_with(prefix))
            {
                continue;
            }
        }

        out.push_str(line);
        out.push('\n');
    }

    out
}

fn count_yaml_proxies(yaml: &str) -> usize {
    let mut in_proxies = false;
    let mut item_indent: Option<usize> = None;
    let mut count = 0usize;
    for line in yaml.lines() {
        let trimmed = line.trim_start();
        let indent = line.len().saturating_sub(trimmed.len());
        let is_seq_item = trimmed.starts_with("- ") || trimmed == "-";
        if indent == 0 {
            if trimmed.starts_with("proxies:") {
                in_proxies = true;
                item_indent = None;
                continue;
            }
            if !trimmed.is_empty() && !trimmed.starts_with('#') && !is_seq_item {
                in_proxies = false;
                item_indent = None;
                continue;
            }
        }
        if in_proxies && is_seq_item {
            let expected = *item_indent.get_or_insert(indent);
            if indent == expected {
                count += 1;
            }
        }
    }
    count
}

async fn wait_for_controller_ready(
    ctrl_port: u16,
    secret: &str,
    child: &mut Child,
) -> Result<String, String> {
    let client = build_loopback_client().map_err(|e| e.to_string())?;
    let url = format!("http://127.0.0.1:{ctrl_port}/version");

    // Allow up to 30s on first start in case mihomo downloads Country.mmdb / GeoSite.dat.
    for _ in 0..120 {
        if let Ok(Some(exit)) = child.try_wait() {
            let mut combined = String::new();
            if let Some(mut out_pipe) = child.stdout.take() {
                let _ = out_pipe.read_to_string(&mut combined).await;
            }
            if let Some(mut err_pipe) = child.stderr.take() {
                let mut err_buf = String::new();
                let _ = err_pipe.read_to_string(&mut err_buf).await;
                if !err_buf.is_empty() {
                    if !combined.is_empty() {
                        combined.push('\n');
                    }
                    combined.push_str(&err_buf);
                }
            }
            let detail = combined
                .lines()
                .rev()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("");
            return Err(if detail.is_empty() {
                format!("代理核心启动失败并退出 ({exit})")
            } else {
                format!("订阅配置校验失败：{detail}")
            });
        }
        if let Ok(resp) = client.get(&url).bearer_auth(secret).send().await
            && resp.status().is_success()
            && let Ok(val) = resp.json::<Value>().await
        {
            let ver = val
                .get("version")
                .and_then(Value::as_str)
                .unwrap_or("mihomo")
                .to_owned();
            return Ok(ver);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Err("等待代理核心就绪超时，请检查订阅 YAML 是否有效".to_owned())
}

fn is_builtin_direct_or_reject(name: &str) -> bool {
    matches!(
        name,
        "DIRECT" | "REJECT" | "REJECT-DROP" | "PASS" | "COMPATIBLE" | "GLOBAL"
    )
}

fn pick_default_global_target(proxies_payload: &Value) -> Option<String> {
    let proxies = proxies_payload.get("proxies")?.as_object()?;
    let global = proxies.get("GLOBAL")?;
    let current = global.get("now").and_then(Value::as_str).unwrap_or("");
    if !current.is_empty() && !is_builtin_direct_or_reject(current) {
        return None;
    }
    let all: Vec<&str> = global
        .get("all")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    // 1. Prefer the subscription's primary Selector group in declared order.
    for candidate in &all {
        if is_builtin_direct_or_reject(candidate) {
            continue;
        }
        let kind = proxies
            .get(*candidate)
            .and_then(|v| v.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if kind == "Selector" {
            return Some((*candidate).to_owned());
        }
    }
    // 2. Next prefer auto/fallback/load-balance group.
    for candidate in &all {
        if is_builtin_direct_or_reject(candidate) {
            continue;
        }
        let kind = proxies
            .get(*candidate)
            .and_then(|v| v.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if matches!(kind, "URLTest" | "Fallback" | "LoadBalance") {
            return Some((*candidate).to_owned());
        }
    }
    // 3. Fallback to first non-builtin proxy node.
    all.into_iter()
        .find(|name| !is_builtin_direct_or_reject(name))
        .map(str::to_owned)
}

async fn ensure_global_proxy_selected(ctrl_port: u16, secret: &str) {
    let Ok(client) = build_loopback_client() else {
        return;
    };
    let Ok(resp) = client
        .get(format!("http://127.0.0.1:{ctrl_port}/proxies"))
        .bearer_auth(secret)
        .send()
        .await
    else {
        return;
    };
    if !resp.status().is_success() {
        return;
    }
    let Ok(payload) = resp.json::<Value>().await else {
        return;
    };
    if let Some(target) = pick_default_global_target(&payload) {
        let _ = client
            .put(format!("http://127.0.0.1:{ctrl_port}/proxies/GLOBAL"))
            .bearer_auth(secret)
            .json(&json!({ "name": target }))
            .send()
            .await;
    }
}

async fn apply_core_proxy_mode(ctrl_port: u16, secret: &str, mode: &str) -> DesktopResult<()> {
    let clean_mode = normalize_proxy_mode(mode);
    let client = build_loopback_client()?;
    let resp = client
        .patch(format!("http://127.0.0.1:{ctrl_port}/configs"))
        .bearer_auth(secret)
        .json(&json!({ "mode": clean_mode }))
        .send()
        .await
        .map_err(|e| DesktopError::Plugin {
            code: "controller_error".into(),
            message: format!("切换分流模式失败：{e}"),
        })?;
    if !resp.status().is_success() {
        let txt = resp.text().await.unwrap_or_default();
        return Err(DesktopError::Plugin {
            code: "controller_error".into(),
            message: format!("代理核心拒绝切换模式：{txt}"),
        });
    }
    if clean_mode == "global" {
        ensure_global_proxy_selected(ctrl_port, secret).await;
    }
    Ok(())
}

fn build_loopback_client() -> DesktopResult<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| DesktopError::Plugin {
            code: "http_error".into(),
            message: format!("failed creating loopback client: {e}"),
        })
}

async fn pick_free_loopback_port() -> DesktopResult<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    Ok(listener.local_addr()?.port())
}

fn generate_random_secret() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill(&mut bytes);
    hex::encode(bytes)
}

fn parse_host_port(raw: &str, default_port: u16) -> DesktopResult<(String, u16)> {
    let clean = raw
        .trim()
        .trim_start_matches("turns://")
        .trim_start_matches("turn://")
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let host_port = clean.split('/').next().unwrap_or(clean);
    if let Some((h, p)) = host_port.rsplit_once(':')
        && let Ok(port) = p.parse::<u16>()
        && !h.trim().is_empty()
    {
        return Ok((h.trim().to_owned(), port));
    }
    if host_port.is_empty() {
        return Err(DesktopError::Plugin {
            code: "invalid_turn_target".into(),
            message: "empty TURN target".into(),
        });
    }
    Ok((host_port.to_owned(), default_port))
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn load_routing(storage: &DesktopStorage) -> NetProxyRouting {
    let mut routing = storage
        .items(STORAGE_NAMESPACE)
        .ok()
        .and_then(|snap| snap.items.get(ROUTING_STORAGE_KEY).cloned())
        .and_then(|raw| serde_json::from_str::<NetProxyRouting>(&raw).ok())
        .unwrap_or_default();
    routing.proxy_mode = normalize_proxy_mode(&routing.proxy_mode).to_owned();
    routing
}

fn save_routing(storage: &DesktopStorage, routing: &NetProxyRouting) {
    if let Ok(encoded) = serde_json::to_string(routing) {
        let mut insert = HashMap::new();
        insert.insert(ROUTING_STORAGE_KEY.to_owned(), encoded);
        let _ = storage.update(STORAGE_NAMESPACE, &insert, &[]);
    }
}

fn load_profiles(storage: &DesktopStorage) -> Vec<StoredProxyProfile> {
    let mut profiles = storage
        .items(STORAGE_NAMESPACE)
        .ok()
        .and_then(|snap| snap.items.get(PROFILES_STORAGE_KEY).cloned())
        .and_then(|raw| serde_json::from_str::<Vec<StoredProxyProfile>>(&raw).ok())
        .unwrap_or_default();
    for p in &mut profiles {
        if p.node_count == 0 {
            p.node_count = count_yaml_proxies(&p.yaml);
        }
    }
    profiles
}

fn save_profiles(storage: &DesktopStorage, profiles: &[StoredProxyProfile]) {
    if let Ok(encoded) = serde_json::to_string(profiles) {
        let mut insert = HashMap::new();
        insert.insert(PROFILES_STORAGE_KEY.to_owned(), encoded);
        let _ = storage.update(STORAGE_NAMESPACE, &insert, &[]);
    }
}

fn load_applied_system_proxy(storage: &DesktopStorage) -> Option<AppliedSystemProxy> {
    storage
        .items(STORAGE_NAMESPACE)
        .ok()
        .and_then(|snap| snap.items.get(SYSTEM_PROXY_MARKER_KEY).cloned())
        .and_then(|raw| serde_json::from_str::<AppliedSystemProxy>(&raw).ok())
}

fn save_applied_system_proxy(storage: &DesktopStorage, applied: Option<&AppliedSystemProxy>) {
    if let Some(marker) = applied {
        if let Ok(encoded) = serde_json::to_string(marker) {
            let mut insert = HashMap::new();
            insert.insert(SYSTEM_PROXY_MARKER_KEY.to_owned(), encoded);
            let _ = storage.update(STORAGE_NAMESPACE, &insert, &[]);
        }
    } else {
        let empty = HashMap::new();
        let remove = [SYSTEM_PROXY_MARKER_KEY.to_owned()];
        let _ = storage.update(STORAGE_NAMESPACE, &empty, &remove);
    }
}

/* =========================== Native OS System Proxy Controller =========================== */

#[cfg(any(target_os = "macos", test))]
fn parse_macos_default_interface(route_output: &str) -> Option<String> {
    for line in route_output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("interface:") {
            let iface = rest.trim();
            if !iface.is_empty() {
                return Some(iface.to_owned());
            }
        }
    }
    None
}

#[cfg(any(target_os = "macos", test))]
fn parse_macos_service_for_device(order_output: &str, device: &str) -> Option<String> {
    let mut current_service: Option<String> = None;
    for raw_line in order_output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("(*)") {
            current_service = None;
            continue;
        }
        if let Some(rest) = line.strip_prefix("(Hardware Port:") {
            if let Some(dev_pos) = rest.find("Device:") {
                let dev_val = rest[dev_pos + "Device:".len()..]
                    .trim_end_matches(')')
                    .trim();
                if dev_val == device
                    && let Some(svc) = current_service.take()
                {
                    return Some(svc);
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix('(')
            && let Some((idx, name)) = rest.split_once(')')
            && !idx.is_empty()
            && idx.chars().all(|c| c.is_ascii_digit())
        {
            let clean = name.trim();
            current_service = (!clean.is_empty()).then(|| clean.to_owned());
        }
    }
    None
}

#[cfg(any(target_os = "macos", test))]
fn parse_macos_fallback_services(order_output: &str) -> Vec<String> {
    let mut preferred = Vec::new();
    let mut others = Vec::new();
    for raw_line in order_output.lines() {
        let line = raw_line.trim();
        if line.starts_with("(*)") || line.starts_with("(Hardware Port:") {
            continue;
        }
        if let Some(rest) = line.strip_prefix('(')
            && let Some((idx, name)) = rest.split_once(')')
            && !idx.is_empty()
            && idx.chars().all(|c| c.is_ascii_digit())
        {
            let clean = name.trim();
            if clean.is_empty() {
                continue;
            }
            let lower = clean.to_ascii_lowercase();
            if lower.contains("wi-fi")
                || lower.contains("wifi")
                || lower.contains("ethernet")
                || lower.contains("lan")
            {
                preferred.push(clean.to_owned());
            } else if !lower.contains("thunderbolt bridge") && !lower.contains("bluetooth") {
                others.push(clean.to_owned());
            }
        }
    }
    if !preferred.is_empty() {
        return preferred;
    }
    others
}

#[cfg(any(target_os = "macos", test))]
fn parse_macos_proxy_matches(getproxy_output: &str, expected_port: u16) -> bool {
    let mut server = "";
    let mut port: Option<u16> = None;
    for line in getproxy_output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Server:") {
            server = rest.trim();
        } else if let Some(rest) = trimmed.strip_prefix("Port:") {
            port = rest.trim().parse::<u16>().ok();
        }
    }
    server == "127.0.0.1" && port == Some(expected_port)
}

#[cfg(target_os = "macos")]
fn detect_macos_network_services() -> Vec<String> {
    let order_out = std::process::Command::new("/usr/sbin/networksetup")
        .arg("-listnetworkserviceorder")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();

    if let Ok(route_out) = std::process::Command::new("/sbin/route")
        .args(["-n", "get", "default"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        && route_out.status.success()
    {
        let route_text = String::from_utf8_lossy(&route_out.stdout);
        if let Some(iface) = parse_macos_default_interface(&route_text)
            && let Some(svc) = parse_macos_service_for_device(&order_out, &iface)
        {
            return vec![svc];
        }
    }

    let fallback = parse_macos_fallback_services(&order_out);
    if fallback.is_empty() {
        vec!["Wi-Fi".to_owned()]
    } else {
        fallback
    }
}

#[cfg(target_os = "macos")]
fn run_networksetup(args: &[&str]) -> DesktopResult<()> {
    let output = std::process::Command::new("/usr/sbin/networksetup")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| DesktopError::Plugin {
            code: "system_proxy_failed".into(),
            message: format!("调用 macOS networksetup 失败：{e}"),
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        return Err(DesktopError::Plugin {
            code: "system_proxy_failed".into(),
            message: if detail.is_empty() {
                format!("设置 macOS 系统代理失败 ({})", output.status)
            } else {
                format!("设置 macOS 系统代理失败：{detail}")
            },
        });
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn enable_os_system_proxy_blocking(port: u16) -> DesktopResult<AppliedSystemProxy> {
    const BYPASS: &[&str] = &[
        "127.0.0.1",
        "localhost",
        "::1",
        "*.local",
        "169.254/16",
        "10.0.0.0/8",
        "172.16.0.0/12",
        "192.168.0.0/16",
    ];

    let services = detect_macos_network_services();
    let port_str = port.to_string();
    let mut configured = Vec::new();
    let mut last_err: Option<DesktopError> = None;

    for svc in &services {
        let res = run_networksetup(&["-setwebproxy", svc, "127.0.0.1", &port_str])
            .and_then(|()| run_networksetup(&["-setsecurewebproxy", svc, "127.0.0.1", &port_str]))
            .and_then(|()| {
                run_networksetup(&["-setsocksfirewallproxy", svc, "127.0.0.1", &port_str])
            })
            .and_then(|()| run_networksetup(&["-setwebproxystate", svc, "on"]))
            .and_then(|()| run_networksetup(&["-setsecurewebproxystate", svc, "on"]))
            .and_then(|()| run_networksetup(&["-setsocksfirewallproxystate", svc, "on"]));
        match res {
            Ok(()) => {
                let mut bypass_args = Vec::with_capacity(2 + BYPASS.len());
                bypass_args.push("-setproxybypassdomains");
                bypass_args.push(svc.as_str());
                bypass_args.extend_from_slice(BYPASS);
                let _ = run_networksetup(&bypass_args);
                configured.push(svc.clone());
            }
            Err(err) => last_err = Some(err),
        }
    }

    if configured.is_empty() {
        return Err(last_err.unwrap_or_else(|| DesktopError::Plugin {
            code: "system_proxy_failed".into(),
            message: "未找到可用的 macOS 网络服务以开启系统代理".into(),
        }));
    }

    info!(port, services = ?configured, "enabled macOS system proxy for Pigu Clash");
    Ok(AppliedSystemProxy {
        port,
        services: configured,
    })
}

#[cfg(target_os = "macos")]
fn clear_os_system_proxy_blocking(applied: &AppliedSystemProxy) {
    let mut services = applied.services.clone();
    for current in detect_macos_network_services() {
        if !services.iter().any(|s| s == &current) {
            services.push(current);
        }
    }

    let checks = [
        ("-getwebproxy", "-setwebproxystate"),
        ("-getsecurewebproxy", "-setsecurewebproxystate"),
        ("-getsocksfirewallproxy", "-setsocksfirewallproxystate"),
    ];

    for svc in &services {
        for (get_flag, set_flag) in checks {
            let matches = std::process::Command::new("/usr/sbin/networksetup")
                .args([get_flag, svc])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()
                .filter(|o| o.status.success())
                .is_some_and(|o| {
                    parse_macos_proxy_matches(&String::from_utf8_lossy(&o.stdout), applied.port)
                });
            if matches {
                let _ = run_networksetup(&[set_flag, svc, "off"]);
            }
        }
    }
    info!(port = applied.port, services = ?services, "restored macOS system proxy");
}

#[cfg(target_os = "windows")]
fn run_reg(args: &[&str]) -> DesktopResult<()> {
    use std::os::windows::process::CommandExt;
    let output = std::process::Command::new("reg.exe")
        .args(args)
        .stdin(Stdio::null())
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|e| DesktopError::Plugin {
            code: "system_proxy_failed".into(),
            message: format!("调用 Windows reg.exe 失败：{e}"),
        })?;
    if !output.status.success() {
        return Err(DesktopError::Plugin {
            code: "system_proxy_failed".into(),
            message: format!("设置 Windows 系统代理失败 ({})", output.status),
        });
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn enable_os_system_proxy_blocking(port: u16) -> DesktopResult<AppliedSystemProxy> {
    const REG_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings";
    const BYPASS: &str = "localhost;127.*;10.*;172.16.*;172.17.*;172.18.*;172.19.*;172.20.*;172.21.*;172.22.*;172.23.*;172.24.*;172.25.*;172.26.*;172.27.*;172.28.*;172.29.*;172.30.*;172.31.*;192.168.*;<local>";
    let server = format!("127.0.0.1:{port}");
    run_reg(&[
        "add",
        REG_KEY,
        "/v",
        "ProxyServer",
        "/t",
        "REG_SZ",
        "/d",
        &server,
        "/f",
    ])?;
    run_reg(&[
        "add",
        REG_KEY,
        "/v",
        "ProxyOverride",
        "/t",
        "REG_SZ",
        "/d",
        BYPASS,
        "/f",
    ])?;
    run_reg(&[
        "add",
        REG_KEY,
        "/v",
        "ProxyEnable",
        "/t",
        "REG_DWORD",
        "/d",
        "1",
        "/f",
    ])?;
    info!(port, "enabled Windows system proxy for Pigu Clash");
    Ok(AppliedSystemProxy {
        port,
        services: Vec::new(),
    })
}

#[cfg(target_os = "windows")]
fn clear_os_system_proxy_blocking(applied: &AppliedSystemProxy) {
    use std::os::windows::process::CommandExt;
    const REG_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings";
    let expected = format!("127.0.0.1:{}", applied.port);
    let matches = std::process::Command::new("reg.exe")
        .args(["query", REG_KEY, "/v", "ProxyServer"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .is_some_and(|o| String::from_utf8_lossy(&o.stdout).contains(&expected));
    if matches {
        let _ = run_reg(&[
            "add",
            REG_KEY,
            "/v",
            "ProxyEnable",
            "/t",
            "REG_DWORD",
            "/d",
            "0",
            "/f",
        ]);
        info!(port = applied.port, "restored Windows system proxy");
    }
}

#[cfg(target_os = "linux")]
fn enable_os_system_proxy_blocking(port: u16) -> DesktopResult<AppliedSystemProxy> {
    let port_str = port.to_string();
    let cmds: &[&[&str]] = &[
        &["set", "org.gnome.system.proxy.http", "host", "'127.0.0.1'"],
        &["set", "org.gnome.system.proxy.http", "port", &port_str],
        &["set", "org.gnome.system.proxy.https", "host", "'127.0.0.1'"],
        &["set", "org.gnome.system.proxy.https", "port", &port_str],
        &["set", "org.gnome.system.proxy.socks", "host", "'127.0.0.1'"],
        &["set", "org.gnome.system.proxy.socks", "port", &port_str],
        &[
            "set",
            "org.gnome.system.proxy",
            "ignore-hosts",
            "['localhost', '127.0.0.0/8', '::1', '10.0.0.0/8', '172.16.0.0/12', '192.168.0.0/16']",
        ],
        &["set", "org.gnome.system.proxy", "mode", "'manual'"],
    ];
    for args in cmds {
        let status = std::process::Command::new("gsettings")
            .args(*args)
            .stdin(Stdio::null())
            .status()
            .map_err(|e| DesktopError::Plugin {
                code: "system_proxy_failed".into(),
                message: format!("当前 Linux 桌面未安装 gsettings，无法自动设置系统代理：{e}"),
            })?;
        if !status.success() {
            return Err(DesktopError::Plugin {
                code: "system_proxy_failed".into(),
                message: format!("设置 Linux 系统代理失败 ({status})"),
            });
        }
    }
    Ok(AppliedSystemProxy {
        port,
        services: Vec::new(),
    })
}

#[cfg(target_os = "linux")]
fn clear_os_system_proxy_blocking(applied: &AppliedSystemProxy) {
    let expected = applied.port.to_string();
    let matches = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.system.proxy.http", "port"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == expected);
    if matches {
        let _ = std::process::Command::new("gsettings")
            .args(["set", "org.gnome.system.proxy", "mode", "'none'"])
            .stdin(Stdio::null())
            .status();
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn enable_os_system_proxy_blocking(_port: u16) -> DesktopResult<AppliedSystemProxy> {
    Err(DesktopError::Plugin {
        code: "unsupported_platform".into(),
        message: "当前系统暂不支持自动设置系统代理".into(),
    })
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn clear_os_system_proxy_blocking(_applied: &AppliedSystemProxy) {}

fn list_target_plugins(storage: &DesktopStorage) -> Vec<Value> {
    let Ok(list) = crate::plugins::build_plugin_list(storage) else {
        return Vec::new();
    };
    list.into_iter()
        .filter_map(|item| {
            let id = item.get("id")?.as_str()?.to_owned();
            if id == "pigu-clash" {
                return None;
            }
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_owned();
            let enabled = item.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            Some(json!({ "id": id, "name": name, "enabled": enabled }))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_clash_yaml_strips_tun_and_overrides_ports() {
        let input = "\
port: 7890
mixed-port: 7891
allow-lan: true
external-controller: 0.0.0.0:9090
tun:
  enable: true
  stack: system
  auto-route: true
proxies:
  - { name: HK-01, type: ss, server: 1.2.3.4, port: 443 }
  - { name: US-01, type: vmess, server: 5.6.7.8, port: 443 }
proxy-groups:
  - name: Proxy
    type: select
    proxies:
      - HK-01
";
        let sanitized = sanitize_clash_yaml(input, 41234, 41236, 41235, "abc123", "rule");
        assert!(sanitized.contains("mixed-port: 41234"));
        assert!(sanitized.contains("mode: rule"));
        assert!(sanitized.contains("name: pigu-global"));
        assert!(sanitized.contains("port: 41236"));
        assert!(sanitized.contains("proxy: GLOBAL"));
        assert!(sanitized.contains("allow-lan: false"));
        assert!(sanitized.contains("bind-address: 127.0.0.1"));
        assert!(sanitized.contains("external-controller: 127.0.0.1:41235"));
        assert!(!sanitized.contains("auto-route: true"));
        assert!(!sanitized.contains("port: 7890"));
        assert!(sanitized.contains("HK-01"));
        assert!(sanitized.contains("proxy-groups:"));
        assert_eq!(count_yaml_proxies(&sanitized), 2);
    }

    #[test]
    fn sanitize_strips_duplicate_log_level_and_counts_zero_indent_proxies() {
        let input = "\
log-level: info
mode: rule
proxies:
- name: US-West-1
  type: socks5
  server: 1.1.1.1
  port: 443
  alpn:
    - h2
- name: US-West-2
  type: socks5
  server: 2.2.2.2
  port: 443
proxy-groups:
- name: Proxy
  type: select
";
        let sanitized = sanitize_clash_yaml(input, 41234, 41236, 41235, "sec", "global");
        assert_eq!(sanitized.matches("log-level:").count(), 1);
        assert_eq!(sanitized.matches("mode:").count(), 1);
        assert!(sanitized.contains("mode: global"));
        assert_eq!(count_yaml_proxies(&sanitized), 2);
    }

    #[test]
    fn picks_primary_selector_for_global_when_stuck_on_direct() {
        let payload = json!({
            "proxies": {
                "GLOBAL": {
                    "type": "Selector",
                    "now": "DIRECT",
                    "all": ["DIRECT", "REJECT", "节点选择", "自动选择", "HK-01"]
                },
                "节点选择": { "type": "Selector", "now": "HK-01" },
                "自动选择": { "type": "URLTest", "now": "HK-01" },
                "HK-01": { "type": "Shadowsocks" }
            }
        });
        assert_eq!(
            pick_default_global_target(&payload).as_deref(),
            Some("节点选择")
        );

        let already_selected = json!({
            "proxies": {
                "GLOBAL": {
                    "type": "Selector",
                    "now": "HK-01",
                    "all": ["DIRECT", "节点选择", "HK-01"]
                },
                "节点选择": { "type": "Selector", "now": "HK-01" }
            }
        });
        assert_eq!(pick_default_global_target(&already_selected), None);
    }

    #[test]
    fn parse_host_port_handles_turn_and_plain_hosts() {
        assert_eq!(
            parse_host_port("draw.pigutoken.com:5349", 5349).ok(),
            Some(("draw.pigutoken.com".to_owned(), 5349))
        );
        assert_eq!(
            parse_host_port("turns://draw.pigutoken.com:5349", 5349).ok(),
            Some(("draw.pigutoken.com".to_owned(), 5349))
        );
        assert_eq!(
            parse_host_port("draw.pigutoken.com", 5349).ok(),
            Some(("draw.pigutoken.com".to_owned(), 5349))
        );
    }

    #[test]
    fn parses_macos_network_services_and_proxy_ownership() {
        let route = "\
   route to: default
destination: default
  interface: en0
";
        assert_eq!(parse_macos_default_interface(route).as_deref(), Some("en0"));

        let order = "\
An asterisk (*) denotes that a network service is disabled.
(1) WT16
(Hardware Port: WT16, Device: en5)

(*) Disabled LAN
(Hardware Port: USB LAN, Device: en7)

(2) Thunderbolt Bridge
(Hardware Port: Thunderbolt Bridge, Device: bridge0)

(3) Wi-Fi
(Hardware Port: Wi-Fi, Device: en0)
";
        assert_eq!(
            parse_macos_service_for_device(order, "en0").as_deref(),
            Some("Wi-Fi")
        );
        assert_eq!(
            parse_macos_service_for_device(order, "en5").as_deref(),
            Some("WT16")
        );
        assert_eq!(parse_macos_service_for_device(order, "en7"), None);
        assert_eq!(
            parse_macos_fallback_services(order),
            vec!["Wi-Fi".to_owned()]
        );

        let getproxy = "\
Enabled: Yes
Server: 127.0.0.1
Port: 54321
Authenticated Proxy Enabled: 0
";
        assert!(parse_macos_proxy_matches(getproxy, 54321));
        assert!(!parse_macos_proxy_matches(getproxy, 7890));
    }
}
