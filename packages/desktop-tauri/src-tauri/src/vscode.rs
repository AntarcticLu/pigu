//! Native Rust host for Pigu's embedded VS Code (`code serve-web`) panel and popout window.
//!
//! Replaces `packages/gui-plugins/src/vscode/{main,remote-ssh}.ts` for the Tauri v2 desktop shell:
//! - Starts a lightweight loopback proxy + Bridge Hub (`/__pigu_bridge/*`) immediately on boot so
//!   AI tools can detect and activate VS Code on demand without eagerly spawning `code serve-web`.
//! - Launches local `code serve-web` lazily on first open with `--server-data-dir`, minimal editor
//!   settings, and the `pigu.pigu-bridge` extension installed.
//! - Launches remote SSH `code serve-web` over `SshHost::live_connection` (`ControlMaster` reuse +
//!   `-L` web forward + `-R` reverse bridge tunnel) for remote SSH workspaces.
//! - Hosts VS Code docked inside a native child `WebView` (`EmbedManager`) or popped out into a
//!   standalone `WebviewWindow` with automatic dock-back on window close.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use base64::Engine;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::webview::{NewWindowResponse, PageLoadEvent};
use tauri::window::Color;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_opener::OpenerExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex as AsyncMutex, oneshot};
use tracing::{debug, info, warn};

use crate::embeds::{EmbedManager, EmbedOptions};
use crate::error::{DesktopError, DesktopResult};
use crate::proxy::{
    LoopbackProxy, ProxyConfig, spawn_loopback_proxy, spawn_loopback_proxy_with_routes,
};
use crate::ssh::{SshHost, SshLiveConnection, ssh_executable};
use crate::vscode_bridge::{
    BridgeHub, EXTENSION_DIR_NAME, EXTENSION_ID, EXTENSION_JS, EXTENSION_PACKAGE_JSON,
    EXTENSION_VERSION, build_minimal_settings_value, ensure_bridge_extension,
    normalize_bridge_scope, server_data_dir, write_bridge_config, write_minimal_editor_settings,
};

const PREFERRED_SERVE_WEB_PORT: u16 = 48731;
const REMOTE_PROXY_PORT_BASE: u16 = 48732;
const REMOTE_PROXY_PORT_SPAN: u16 = 100;
const LOCAL_START_TIMEOUT: Duration = Duration::from_secs(30);
const REMOTE_SETUP_TIMEOUT: Duration = Duration::from_secs(120);
const REMOTE_SERVE_WEB_TIMEOUT: Duration = Duration::from_secs(120);

const MINIMAL_EDITOR_STYLE: &str = r#"<style id="pigu-vscode-minimal">
  html, body { overflow: hidden !important; }
  .part.activitybar { display: none !important; }
  .split-view-view:has(> .part.titlebar) { display: none !important; }
  .split-view-view:has(> .part.titlebar) + .split-view-view { top: 0 !important; height: calc(100% - 22px) !important; }
  .split-view-view:has(> .part.titlebar) + .split-view-view .monaco-grid-view,
  .split-view-view:has(> .part.titlebar) + .split-view-view .monaco-split-view2,
  .split-view-view:has(> .part.titlebar) + .split-view-view .part.editor,
  .split-view-view:has(> .part.titlebar) + .split-view-view .part.editor > .content { height: 100% !important; }
  #status\.workbench\.keyboardLayout,
  #status\.notifications,
  .notifications-toasts { display: none !important; }
</style>"#;

/// Input payload for `vscode.pane` -> `open`.
#[derive(Debug, Deserialize)]
pub(crate) struct OpenRequest {
    pub(crate) binding: String,
    pub(crate) directory: String,
    #[serde(rename = "serverID")]
    pub(crate) server_id: Option<String>,
    #[serde(rename = "serverName")]
    pub(crate) server_name: Option<String>,
    pub(crate) file: Option<String>,
    pub(crate) line: Option<i64>,
    #[serde(rename = "endLine")]
    pub(crate) end_line: Option<i64>,
    pub(crate) theme: Option<String>,
}

/// Output payload for `vscode.pane` -> `open`.
#[derive(Debug, Serialize)]
pub(crate) struct OpenResponse {
    pub(crate) embed: String,
    pub(crate) phase: String,
    #[serde(rename = "poppedOut")]
    pub(crate) popped_out: bool,
}

#[derive(Debug, Deserialize)]
struct OpenFileRequest {
    binding: String,
    directory: String,
    #[serde(rename = "serverID")]
    server_id: Option<String>,
    path: String,
    line: Option<i64>,
    #[serde(rename = "endLine")]
    end_line: Option<i64>,
    #[serde(rename = "preserveFocus")]
    preserve_focus: Option<bool>,
    reveal: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct BindingOnly {
    binding: String,
}

#[derive(Debug, Deserialize)]
struct PopoutRequest {
    binding: String,
    x: Option<f64>,
    y: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct ActionRequest {
    binding: String,
    action: String,
}

#[derive(Debug, Deserialize)]
struct ThemeRequest {
    theme: String,
}

#[derive(Debug, Deserialize)]
struct RemoteSetupResult {
    #[serde(rename = "codeBin")]
    code_bin: String,
    #[serde(rename = "remoteWebPort")]
    remote_web_port: u16,
    #[serde(rename = "remoteBridgePort")]
    remote_bridge_port: u16,
    home: String,
}

struct LocalServeWeb {
    child: Child,
}

struct RemoteServeWeb {
    origin: String,
    token: String,
    home: String,
    control_path: Option<PathBuf>,
    child: Child,
    stdin: Option<ChildStdin>,
    proxy: LoopbackProxy,
}

impl RemoteServeWeb {
    async fn shutdown(&mut self) {
        drop(self.stdin.take());
        self.proxy.stop();
        let _ = self.child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(3), self.child.wait()).await;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoadState {
    Loading,
    Ready,
    Failed,
}

struct BindingState {
    embed_id: String,
    directory: String,
    server_id: Option<String>,
    server_name: Option<String>,
    loaded_origin: Arc<RwLock<String>>,
    current_url: String,
    loaded_state: LoadState,
    sidebar_collapsed_once: bool,
    popout_label: Option<String>,
}

/// Coordinates local and remote SSH `code serve-web` instances, Bridge Hub, and native VS Code views.
pub struct VsCodeHost {
    bridge: BridgeHub,
    local_proxy: AsyncMutex<Option<LoopbackProxy>>,
    local_server: AsyncMutex<Option<LocalServeWeb>>,
    remote_servers: AsyncMutex<HashMap<String, RemoteServeWeb>>,
    bindings: Arc<std::sync::Mutex<HashMap<String, BindingState>>>,
    theme: Arc<RwLock<String>>,
    local_web_token: String,
    app_handle: Arc<RwLock<Option<AppHandle>>>,
}

impl VsCodeHost {
    /// Creates an idle VS Code host (does not spawn `code serve-web` until first open).
    #[must_use]
    pub fn new() -> Self {
        let local_bridge_token = generate_hex_token();
        let local_web_token = generate_hex_token();
        let bindings: Arc<std::sync::Mutex<HashMap<String, BindingState>>> =
            Arc::new(std::sync::Mutex::new(HashMap::new()));
        let app_handle: Arc<RwLock<Option<AppHandle>>> = Arc::new(RwLock::new(None));

        let bindings_for_open = Arc::clone(&bindings);
        let is_folder_open = Arc::new(move |scope_key: &str| {
            bindings_for_open.lock().is_ok_and(|map| {
                map.values().any(|entry| {
                    entry.loaded_state != LoadState::Failed
                        && normalize_bridge_scope(&entry.directory, entry.server_id.as_deref())
                            == scope_key
                })
            })
        });

        let app_for_activate = Arc::clone(&app_handle);
        let on_activate = Arc::new(move |directory: &str, server_id: Option<&str>| {
            let Some(app) = app_for_activate.read().ok().and_then(|g| g.clone()) else {
                return;
            };
            let normalized = normalize_server_id(server_id);
            let event = match normalized {
                Some(sid) => json!({ "type": "activate", "directory": directory, "serverID": sid }),
                None => json!({ "type": "activate", "directory": directory }),
            };
            emit_vscode_event(&app, "*", &event);
        });

        let bridge = BridgeHub::new(local_bridge_token, on_activate, is_folder_open);

        Self {
            bridge,
            local_proxy: AsyncMutex::new(None),
            local_server: AsyncMutex::new(None),
            remote_servers: AsyncMutex::new(HashMap::new()),
            bindings,
            theme: Arc::new(RwLock::new("dark".to_owned())),
            local_web_token,
            app_handle,
        }
    }

    /// Registers the Tauri `AppHandle` and eagerly starts the lightweight Bridge Hub proxy.
    pub fn init(&self, app: AppHandle) {
        if let Ok(mut guard) = self.app_handle.write() {
            *guard = Some(app.clone());
        }
        tauri::async_runtime::spawn(async move {
            let state = app.state::<crate::AppState>();
            if let Err(err) = state.vscode.ensure_local_proxy().await {
                warn!("failed starting eager VS Code bridge proxy: {err}");
            }
        });
    }

    /// Dispatches a `PluginCall` targeting `vscode.pane`.
    pub async fn handle_call(
        &self,
        app: &AppHandle,
        embeds: &EmbedManager,
        ssh: &SshHost,
        method: &str,
        input: Value,
    ) -> DesktopResult<Value> {
        match method {
            "open" => {
                let req: OpenRequest = serde_json::from_value(input)?;
                let resp = self.open(app, embeds, ssh, req).await?;
                Ok(serde_json::to_value(resp)?)
            }
            "openFile" => {
                let req: OpenFileRequest = serde_json::from_value(input)?;
                self.open_file(app, req).await;
                Ok(Value::Null)
            }
            "popout" => {
                let req: PopoutRequest = serde_json::from_value(input)?;
                let popped = self.popout(app, embeds, req)?;
                Ok(json!({ "poppedOut": popped }))
            }
            "dock" => {
                let req: BindingOnly = serde_json::from_value(input)?;
                let embed = self.dock(app, embeds, &req.binding)?;
                Ok(json!({ "embed": embed, "poppedOut": false }))
            }
            "focusPopout" => {
                let req: BindingOnly = serde_json::from_value(input)?;
                self.focus_popout(app, &req.binding)?;
                Ok(Value::Null)
            }
            "action" => {
                let req: ActionRequest = serde_json::from_value(input)?;
                self.run_action(app, embeds, &req.binding, &req.action)?;
                Ok(Value::Null)
            }
            "setTheme" => {
                let req: ThemeRequest = serde_json::from_value(input)?;
                self.set_theme(app, &req.theme).await;
                Ok(Value::Null)
            }
            "close" => {
                let req: BindingOnly = serde_json::from_value(input)?;
                self.close(app, embeds, &req.binding)?;
                Ok(Value::Null)
            }
            other => Err(DesktopError::Plugin {
                code: "method".into(),
                message: format!("unknown vscode.pane method: {other}"),
            }),
        }
    }

    /// Terminates all managed `code serve-web` processes, SSH tunnels, and proxies on app exit.
    pub async fn shutdown(&self) {
        self.bridge.dispose();

        {
            let mut guard = self.local_server.lock().await;
            if let Some(mut srv) = guard.take() {
                info!("terminating managed local code serve-web process");
                let _ = srv.child.start_kill();
                let _ = tokio::time::timeout(Duration::from_secs(3), srv.child.wait()).await;
            }
        }

        {
            let mut guard = self.remote_servers.lock().await;
            for (key, mut remote) in guard.drain() {
                info!(server = %key, "terminating remote SSH VS Code tunnel");
                remote.shutdown().await;
                self.bridge.revoke_server_token(&key);
            }
        }

        {
            let mut guard = self.local_proxy.lock().await;
            if let Some(mut proxy) = guard.take() {
                proxy.stop();
            }
        }
    }

    async fn ensure_local_proxy(&self) -> DesktopResult<(String, u16)> {
        let mut guard = self.local_proxy.lock().await;
        if let Some(proxy) = guard.as_ref() {
            return Ok((proxy.origin.clone(), proxy.port));
        }

        let theme_ref = Arc::clone(&self.theme);
        let patcher = Arc::new(move |html: String| {
            let theme = theme_ref
                .read()
                .map_or_else(|_| "dark".to_owned(), |g| g.clone());
            patch_vscode_html(&html, &theme)
        });

        let proxy = spawn_loopback_proxy_with_routes(
            ProxyConfig {
                upstream_origin: String::new(),
                authorization: None,
                isolate_cookies: true,
                html_patcher: Some(patcher),
                enable_cors: false,
                preserve_host: true,
                preferred_port: Some(PREFERRED_SERVE_WEB_PORT),
            },
            Some(self.bridge.router()),
        )
        .await?;

        let origin = proxy.origin.clone();
        let port = proxy.port;
        let data_dir = server_data_dir();
        if let Err(err) = write_bridge_config(&data_dir, &origin, self.bridge.local_token(), None) {
            warn!("failed writing VS Code bridge.json: {err}");
        }
        info!(origin = %origin, "VS Code loopback proxy and Bridge Hub ready");
        *guard = Some(proxy);
        Ok((origin, port))
    }

    async fn ensure_local_server(&self, app: &AppHandle) -> DesktopResult<(String, String)> {
        let (proxy_origin, _) = self.ensure_local_proxy().await?;
        let current_theme = self.current_theme();
        let data_dir = server_data_dir();

        let mut srv_guard = self.local_server.lock().await;
        if let Some(srv) = srv_guard.as_mut() {
            if srv.child.try_wait().ok().flatten().is_none() {
                write_minimal_editor_settings(&data_dir, Some(&current_theme));
                return Ok((proxy_origin, self.local_web_token.clone()));
            }
            warn!("local code serve-web process exited; restarting");
            *srv_guard = None;
            if let Ok(proxy_guard) = self.local_proxy.try_lock()
                && let Some(proxy) = proxy_guard.as_ref()
            {
                proxy.set_upstream(None);
            }
        }

        let Some(code_bin) = find_vscode_binary() else {
            return Err(DesktopError::Plugin {
                code: "not_found".into(),
                message: "Visual Studio Code CLI not found".into(),
            });
        };

        write_minimal_editor_settings(&data_dir, Some(&current_theme));
        if let Err(err) = ensure_bridge_extension(&data_dir) {
            warn!("failed installing pigu.pigu-bridge extension: {err}");
        }

        let data_dir_str = data_dir.to_string_lossy().into_owned();
        let serve_web_args = vec![
            "serve-web".to_owned(),
            "--host".to_owned(),
            "127.0.0.1".to_owned(),
            "--port".to_owned(),
            "0".to_owned(),
            "--connection-token".to_owned(),
            self.local_web_token.clone(),
            "--accept-server-license-terms".to_owned(),
            "--disable-telemetry".to_owned(),
            "--server-data-dir".to_owned(),
            data_dir_str,
        ];

        info!(
            code = %code_bin.display(),
            "starting local code serve-web for Tauri embedded VS Code"
        );

        let mut cmd = build_vscode_command(&code_bin, &serve_web_args);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|err| DesktopError::Plugin {
            code: "failed".into(),
            message: format!("failed to launch code serve-web: {err}"),
        })?;

        let app_clone = app.clone();
        let bindings_clone = Arc::clone(&self.bindings);
        let on_downloading: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            emit_to_matching_server(
                &app_clone,
                &bindings_clone,
                None,
                &json!({ "type": "status", "phase": "downloading" }),
            );
        });

        let upstream_origin =
            wait_for_serve_web_origin(&mut child, LOCAL_START_TIMEOUT, on_downloading).await?;

        info!(
            upstream = %upstream_origin,
            proxy = %proxy_origin,
            "local code serve-web listening"
        );

        {
            let proxy_guard = self.local_proxy.lock().await;
            if let Some(proxy) = proxy_guard.as_ref() {
                proxy.set_upstream(Some(upstream_origin));
            }
        }

        *srv_guard = Some(LocalServeWeb { child });
        Ok((proxy_origin, self.local_web_token.clone()))
    }

    async fn ensure_remote_server(
        &self,
        app: &AppHandle,
        ssh: &SshHost,
        server_key: &str,
    ) -> DesktopResult<(String, String, String)> {
        let Some(ssh_id) = server_key.strip_prefix("ssh:") else {
            return Err(DesktopError::Plugin {
                code: "failed".into(),
                message: "Embedded VS Code only supports local and SSH workspaces.".into(),
            });
        };

        let (_, local_bridge_port) = self.ensure_local_proxy().await?;

        let Some(conn) = ssh.live_connection(ssh_id) else {
            return Err(DesktopError::Plugin {
                code: "failed".into(),
                message:
                    "SSH connection is not ready. Connect to the remote server first and retry."
                        .into(),
            });
        };

        let mut remote_guard = self.remote_servers.lock().await;
        if let Some(existing) = remote_guard.get_mut(server_key) {
            let alive = existing.child.try_wait().ok().flatten().is_none();
            if alive && existing.control_path == conn.control_path {
                return Ok((
                    existing.origin.clone(),
                    existing.token.clone(),
                    existing.home.clone(),
                ));
            }
            existing.shutdown().await;
            remote_guard.remove(server_key);
            self.bridge.revoke_server_token(server_key);
        }

        let remote_web_token = generate_hex_token();
        let remote_bridge_token = generate_hex_token();
        self.bridge
            .register_server_token(server_key, &remote_bridge_token);

        let current_theme = self.current_theme();
        let settings_json = format!(
            "{}\n",
            serde_json::to_string_pretty(&Value::Object(build_minimal_settings_value(Some(
                &current_theme
            ))))?
        );

        let app_dl = app.clone();
        let bindings_dl = Arc::clone(&self.bindings);
        let server_key_dl = server_key.to_owned();
        let on_downloading: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            emit_to_matching_server(
                &app_dl,
                &bindings_dl,
                Some(&server_key_dl),
                &json!({ "type": "status", "phase": "downloading" }),
            );
        });

        let setup = match run_remote_setup(
            &conn,
            server_key,
            &remote_bridge_token,
            &settings_json,
            Arc::clone(&on_downloading),
        )
        .await
        {
            Ok(res) => res,
            Err(err) => {
                self.bridge.revoke_server_token(server_key);
                return Err(err);
            }
        };

        let local_upstream_port = allocate_loopback_port().await?;
        let theme_ref = Arc::clone(&self.theme);
        let patcher = Arc::new(move |html: String| {
            let theme = theme_ref
                .read()
                .map_or_else(|_| "dark".to_owned(), |g| g.clone());
            patch_vscode_html(&html, &theme)
        });

        let proxy = match spawn_loopback_proxy(ProxyConfig {
            upstream_origin: format!("http://127.0.0.1:{local_upstream_port}"),
            authorization: None,
            isolate_cookies: true,
            html_patcher: Some(patcher),
            enable_cors: false,
            preserve_host: true,
            preferred_port: Some(preferred_remote_proxy_port(server_key)),
        })
        .await
        {
            Ok(p) => p,
            Err(err) => {
                self.bridge.revoke_server_token(server_key);
                return Err(err);
            }
        };

        let remote_data_dir = format!(
            "{}/.pigu/vscode-web-server",
            setup.home.trim_end_matches('/')
        );
        let remote_cmd = build_remote_serve_command(
            &setup.code_bin,
            setup.remote_web_port,
            &remote_web_token,
            &remote_bridge_token,
            &remote_data_dir,
        );

        let mut ssh_args = build_ssh_exec_args(&conn);
        ssh_args.extend([
            "-o".to_owned(),
            "ExitOnForwardFailure=yes".to_owned(),
            "-L".to_owned(),
            format!(
                "127.0.0.1:{local_upstream_port}:127.0.0.1:{}",
                setup.remote_web_port
            ),
            "-R".to_owned(),
            format!(
                "127.0.0.1:{}:127.0.0.1:{local_bridge_port}",
                setup.remote_bridge_port
            ),
            conn.host.clone(),
            format!("sh -c {}", shell_quote(&remote_cmd)),
        ]);

        info!(
            server = %server_key,
            host = %conn.host,
            proxy = %proxy.origin,
            "starting remote SSH code serve-web tunnel"
        );

        let mut cmd = Command::new(ssh_executable());
        cmd.args(&ssh_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                self.bridge.revoke_server_token(server_key);
                return Err(DesktopError::Plugin {
                    code: "failed".into(),
                    message: format!("failed spawning SSH VS Code tunnel: {err}"),
                });
            }
        };
        let stdin = child.stdin.take();

        if let Err(err) =
            wait_for_serve_web_origin(&mut child, REMOTE_SERVE_WEB_TIMEOUT, on_downloading).await
        {
            drop(stdin);
            let _ = child.start_kill();
            let _ = child.wait().await;
            self.bridge.revoke_server_token(server_key);
            return Err(err);
        }

        if !wait_for_tcp_port(local_upstream_port, Duration::from_secs(8), &mut child).await {
            drop(stdin);
            let _ = child.start_kill();
            let _ = child.wait().await;
            self.bridge.revoke_server_token(server_key);
            return Err(DesktopError::Plugin {
                code: "failed".into(),
                message: "Remote VS Code tunnel port did not become reachable".into(),
            });
        }

        let origin = proxy.origin.clone();
        let home = setup.home.clone();
        remote_guard.insert(
            server_key.to_owned(),
            RemoteServeWeb {
                origin: origin.clone(),
                token: remote_web_token.clone(),
                home: home.clone(),
                control_path: conn.control_path,
                child,
                stdin,
                proxy,
            },
        );

        Ok((origin, remote_web_token, home))
    }

    async fn open(
        &self,
        app: &AppHandle,
        embeds: &EmbedManager,
        ssh: &SshHost,
        req: OpenRequest,
    ) -> DesktopResult<OpenResponse> {
        let server_id = normalize_server_id(req.server_id.as_deref());

        if let Some(theme) = &req.theme
            && let Ok(mut guard) = self.theme.write()
        {
            (*guard).clone_from(theme);
        }

        let existing_meta = self.bindings.lock().ok().and_then(|map| {
            map.get(&req.binding).map(|e| {
                (
                    e.embed_id.clone(),
                    e.directory.clone(),
                    e.server_id.clone(),
                    e.loaded_origin.read().ok().map(|g| g.clone()),
                    e.loaded_state,
                    e.popout_label.is_some(),
                )
            })
        });

        let should_emit_starting =
            existing_meta
                .as_ref()
                .is_none_or(|(_, _, prev_srv, _, state, _)| {
                    *state != LoadState::Ready || prev_srv != &server_id
                });
        if should_emit_starting {
            emit_vscode_event(
                app,
                &req.binding,
                &json!({ "type": "status", "phase": "starting" }),
            );
        }

        let (origin, token, effective_dir) = if let Some(sid) = server_id.as_deref() {
            match self.ensure_remote_server(app, ssh, sid).await {
                Ok((origin, token, home)) => {
                    let dir = resolve_remote_directory(&req.directory, &home);
                    (origin, token, dir)
                }
                Err(err) => {
                    emit_vscode_error(app, &req.binding, &err);
                    return Err(err);
                }
            }
        } else {
            match self.ensure_local_server(app).await {
                Ok((origin, token)) => (origin, token, req.directory.clone()),
                Err(err) => {
                    emit_vscode_error(app, &req.binding, &err);
                    return Err(err);
                }
            }
        };

        let target_changed =
            existing_meta
                .as_ref()
                .is_some_and(|(_, prev_dir, prev_srv, prev_origin, _, _)| {
                    prev_dir != &effective_dir
                        || prev_srv != &server_id
                        || prev_origin.as_deref() != Some(origin.as_str())
                });
        let should_load = existing_meta
            .as_ref()
            .is_none_or(|(_, _, _, _, state, _)| target_changed || *state != LoadState::Ready);

        if should_load
            && target_changed
            && let Some((_, prev_dir, prev_srv, _, _, _)) = &existing_meta
            && !self.has_other_binding(prev_dir, prev_srv.as_deref(), &req.binding)
        {
            self.bridge
                .mark_folder_closed(prev_dir, prev_srv.as_deref());
        }

        if should_load
            && !self.has_other_binding(&effective_dir, server_id.as_deref(), &req.binding)
        {
            self.bridge
                .mark_folder_opening(&effective_dir, server_id.as_deref());
        }

        if let Some(file_path) = &req.file {
            let abs = resolve_workspace_file(&effective_dir, file_path, server_id.as_deref());
            let mut cmd = json!({
                "type": "openFile",
                "path": abs,
            });
            if let Some(obj) = cmd.as_object_mut() {
                if let Some(line) = req.line {
                    obj.insert("line".into(), json!(line));
                }
                if let Some(end_line) = req.end_line {
                    obj.insert("endLine".into(), json!(end_line));
                }
            }
            self.bridge
                .enqueue(&effective_dir, vec![cmd], server_id.as_deref());
        }

        let workspace_url = build_vscode_url(
            &origin,
            &token,
            &effective_dir,
            server_id.as_deref(),
            req.file.as_deref(),
        );

        if let Some((embed_id, _, _, _, _, popped_out)) = existing_meta {
            if let Ok(mut map) = self.bindings.lock()
                && let Some(entry) = map.get_mut(&req.binding)
            {
                entry.directory.clone_from(&effective_dir);
                entry.server_id.clone_from(&server_id);
                entry.server_name.clone_from(&req.server_name);
                if let Ok(mut orig) = entry.loaded_origin.write() {
                    orig.clone_from(&origin);
                }
                if should_load {
                    if target_changed {
                        entry.sidebar_collapsed_once = false;
                    }
                    entry.loaded_state = LoadState::Loading;
                    entry.current_url.clone_from(&workspace_url);
                }
            }

            if should_load {
                emit_vscode_event(
                    app,
                    &req.binding,
                    &json!({ "type": "status", "phase": "loading" }),
                );
                if !popped_out {
                    embeds.navigate(app, &embed_id, &workspace_url)?;
                }
                return Ok(OpenResponse {
                    embed: embed_id,
                    phase: "loading".into(),
                    popped_out,
                });
            }

            if !popped_out {
                embeds.set_shown(app, &embed_id, true)?;
            }
            emit_vscode_event(
                app,
                &req.binding,
                &json!({ "type": "status", "phase": "ready" }),
            );
            return Ok(OpenResponse {
                embed: embed_id,
                phase: "ready".into(),
                popped_out,
            });
        }

        let loaded_origin = Arc::new(RwLock::new(origin.clone()));
        let bg_color = theme_background_color(&self.current_theme());
        let embed_opts =
            self.build_embed_options(app, &req.binding, Arc::clone(&loaded_origin), bg_color);

        emit_vscode_event(
            app,
            &req.binding,
            &json!({ "type": "status", "phase": "loading" }),
        );

        let embed_id = embeds.create_with_options(app, &workspace_url, embed_opts)?;

        if let Ok(mut map) = self.bindings.lock() {
            map.insert(
                req.binding,
                BindingState {
                    embed_id: embed_id.clone(),
                    directory: effective_dir,
                    server_id,
                    server_name: req.server_name,
                    loaded_origin,
                    current_url: workspace_url,
                    loaded_state: LoadState::Loading,
                    sidebar_collapsed_once: false,
                    popout_label: None,
                },
            );
        }

        Ok(OpenResponse {
            embed: embed_id,
            phase: "loading".into(),
            popped_out: false,
        })
    }

    fn build_embed_options(
        &self,
        app: &AppHandle,
        binding: &str,
        allowed_origin: Arc<RwLock<String>>,
        background_color: Color,
    ) -> EmbedOptions {
        let app_load = app.clone();
        let binding_load = binding.to_owned();
        let registry_load = Arc::clone(&self.bindings);
        let bridge_load = self.bridge.clone();

        let on_page_load = Box::new(
            move |webview: tauri::Webview, payload: tauri::webview::PageLoadPayload<'_>| {
                if payload.event() != PageLoadEvent::Finished {
                    return;
                }
                if payload.url().as_str() == "about:blank" {
                    return;
                }

                let info = registry_load.lock().ok().and_then(|mut map| {
                    let entry = map.get_mut(&binding_load)?;
                    entry.loaded_state = LoadState::Ready;
                    let need_collapse =
                        !entry.sidebar_collapsed_once && entry.popout_label.is_none();
                    if need_collapse {
                        entry.sidebar_collapsed_once = true;
                    }
                    Some((
                        entry.embed_id.clone(),
                        entry.directory.clone(),
                        entry.server_id.clone(),
                        entry.popout_label.is_some(),
                        need_collapse,
                    ))
                });

                let Some((embed_id, directory, server_id, popped_out, need_collapse)) = info else {
                    return;
                };

                let _ = webview.eval(r#"window.dispatchEvent(new Event("resize"))"#);

                let app_ready = app_load.clone();
                let binding_ready = binding_load.clone();
                let bridge_ready = bridge_load.clone();
                tauri::async_runtime::spawn(async move {
                    let state = app_ready.state::<crate::AppState>();
                    if !popped_out {
                        let _ = state.embeds.set_shown(&app_ready, &embed_id, true);
                    }
                    emit_vscode_event(
                        &app_ready,
                        &binding_ready,
                        &json!({ "type": "status", "phase": "ready" }),
                    );
                    if need_collapse {
                        tokio::time::sleep(Duration::from_millis(900)).await;
                        bridge_ready.enqueue(
                            &directory,
                            vec![
                                json!({ "type": "setSidebar", "visible": false }),
                                json!({ "type": "setTerminal", "visible": false }),
                            ],
                            server_id.as_deref(),
                        );
                    }
                });
            },
        );

        let app_nav = app.clone();
        let on_navigation = Box::new(move |url: &url::Url| {
            if url.as_str() == "about:blank" {
                return true;
            }
            let target_origin = url.origin().ascii_serialization();
            let allowed = allowed_origin
                .read()
                .is_ok_and(|orig| orig.trim_end_matches('/') == target_origin);
            if allowed {
                return true;
            }
            if matches!(url.scheme(), "http" | "https") {
                let _ = app_nav.opener().open_url(url.as_str(), None::<&str>);
            }
            false
        });

        let app_new_win = app.clone();
        let on_new_window = Box::new(move |url: url::Url, _features| {
            if matches!(url.scheme(), "http" | "https") {
                let _ = app_new_win.opener().open_url(url.as_str(), None::<&str>);
            }
            NewWindowResponse::Deny
        });

        EmbedOptions {
            background_color: Some(background_color),
            on_page_load: Some(on_page_load),
            on_navigation: Some(on_navigation),
            on_new_window: Some(on_new_window),
        }
    }

    async fn open_file(&self, app: &AppHandle, req: OpenFileRequest) {
        let entry_info = self.bindings.lock().ok().and_then(|map| {
            map.get(&req.binding).map(|e| {
                (
                    e.directory.clone(),
                    e.server_id.clone(),
                    e.popout_label.clone(),
                )
            })
        });

        let server_id = normalize_server_id(
            req.server_id
                .as_deref()
                .or_else(|| entry_info.as_ref().and_then(|(_, s, _)| s.as_deref())),
        );

        let effective_dir = if let Some((dir, _, _)) = &entry_info {
            dir.clone()
        } else if let Some(sid) = server_id.as_deref() {
            let remote_home = self
                .remote_servers
                .lock()
                .await
                .get(sid)
                .map(|r| r.home.clone());
            match remote_home {
                Some(home) => resolve_remote_directory(&req.directory, &home),
                None => req.directory.clone(),
            }
        } else {
            req.directory.clone()
        };

        let abs = resolve_workspace_file(&effective_dir, &req.path, server_id.as_deref());
        let mut cmd = json!({
            "type": "openFile",
            "path": abs,
        });
        if let Some(obj) = cmd.as_object_mut() {
            if let Some(line) = req.line {
                obj.insert("line".into(), json!(line));
            }
            if let Some(end_line) = req.end_line {
                obj.insert("endLine".into(), json!(end_line));
            }
            if let Some(preserve) = req.preserve_focus {
                obj.insert("preserveFocus".into(), json!(preserve));
            }
            if let Some(reveal) = req.reveal {
                obj.insert("reveal".into(), json!(reveal));
            }
        }

        self.bridge
            .enqueue(&effective_dir, vec![cmd], server_id.as_deref());

        if !req.preserve_focus.unwrap_or(false)
            && let Some((_, _, Some(pop_label))) = entry_info
            && let Some(win) = app.get_webview_window(&pop_label)
        {
            let _ = win.show();
            let _ = win.set_focus();
        }
    }

    fn popout(
        &self,
        app: &AppHandle,
        embeds: &EmbedManager,
        req: PopoutRequest,
    ) -> DesktopResult<bool> {
        let info = self.bindings.lock().ok().and_then(|map| {
            let entry = map.get(&req.binding)?;
            let dir_tail = Path::new(&entry.directory)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(&entry.directory)
                .to_owned();
            let host_suffix = match &entry.server_id {
                Some(sid) => {
                    let name = entry.server_name.as_deref().unwrap_or(sid);
                    format!(" ({name})")
                }
                None => String::new(),
            };
            Some((
                entry.embed_id.clone(),
                entry.directory.clone(),
                entry.server_id.clone(),
                entry.current_url.clone(),
                format!("{dir_tail}{host_suffix} — VS Code"),
                entry.popout_label.clone(),
            ))
        });

        let Some((embed_id, directory, server_id, target_url, title, existing_popout)) = info
        else {
            return Ok(false);
        };

        if let Some(label) = existing_popout
            && let Some(win) = app.get_webview_window(&label)
        {
            let _ = win.show();
            let _ = win.set_focus();
            return Ok(true);
        }

        embeds.set_shown(app, &embed_id, false)?;

        let pop_label = format!("vscode-pop-{}", &uuid::Uuid::new_v4().to_string()[..10]);
        let parsed = url::Url::parse(&target_url)
            .map_err(|err| DesktopError::InvalidArgument(format!("invalid popout url: {err}")))?;

        let mut builder = WebviewWindowBuilder::new(app, &pop_label, WebviewUrl::External(parsed))
            .title(title)
            .inner_size(1080.0, 760.0)
            .min_inner_size(520.0, 400.0)
            .background_color(theme_background_color(&self.current_theme()));

        if let (Some(x), Some(y)) = (req.x, req.y) {
            builder = builder.position((x - 180.0).max(0.0), (y - 24.0).max(0.0));
        }

        let pop_window = builder.build()?;

        if let Ok(mut map) = self.bindings.lock()
            && let Some(entry) = map.get_mut(&req.binding)
        {
            entry.popout_label = Some(pop_label.clone());
        }

        self.bridge.enqueue(
            &directory,
            vec![
                json!({ "type": "setSidebar", "visible": true }),
                json!({ "type": "setTerminal", "visible": true }),
            ],
            server_id.as_deref(),
        );

        emit_vscode_event(
            app,
            &req.binding,
            &json!({ "type": "popout", "poppedOut": true, "embed": embed_id }),
        );

        let app_handle = app.clone();
        let binding_key = req.binding;
        let embed_for_close = embed_id;
        let dir_for_close = directory;
        let srv_for_close = server_id;
        pop_window.on_window_event(move |event| {
            if matches!(event, WindowEvent::Destroyed) {
                let handle = app_handle.clone();
                let binding = binding_key.clone();
                let embed = embed_for_close.clone();
                let dir = dir_for_close.clone();
                let srv = srv_for_close.clone();
                tauri::async_runtime::spawn(async move {
                    let state = handle.state::<crate::AppState>();
                    let was_popped = state.vscode.bindings.lock().is_ok_and(|mut map| {
                        map.get_mut(&binding)
                            .is_some_and(|e| e.popout_label.take().is_some())
                    });
                    if !was_popped {
                        return;
                    }
                    state.vscode.bridge.enqueue(
                        &dir,
                        vec![
                            json!({ "type": "setSidebar", "visible": false }),
                            json!({ "type": "setTerminal", "visible": false }),
                        ],
                        srv.as_deref(),
                    );
                    let _ = state.embeds.set_shown(&handle, &embed, true);
                    let _ = state.embeds.eval(
                        &handle,
                        &embed,
                        r#"window.dispatchEvent(new Event("resize"))"#,
                    );
                    emit_vscode_event(
                        &handle,
                        &binding,
                        &json!({ "type": "popout", "poppedOut": false, "embed": embed }),
                    );
                });
            }
        });

        Ok(true)
    }

    fn dock(&self, app: &AppHandle, embeds: &EmbedManager, binding: &str) -> DesktopResult<String> {
        let info = self.bindings.lock().ok().and_then(|mut map| {
            let entry = map.get_mut(binding)?;
            Some((
                entry.embed_id.clone(),
                entry.directory.clone(),
                entry.server_id.clone(),
                entry.popout_label.take(),
            ))
        });

        let Some((embed_id, directory, server_id, pop_label)) = info else {
            return Ok(String::new());
        };

        if let Some(label) = pop_label
            && let Some(win) = app.get_webview_window(&label)
        {
            let _ = win.close();
        }
        self.bridge.enqueue(
            &directory,
            vec![
                json!({ "type": "setSidebar", "visible": false }),
                json!({ "type": "setTerminal", "visible": false }),
            ],
            server_id.as_deref(),
        );
        embeds.set_shown(app, &embed_id, true)?;
        let _ = embeds.eval(
            app,
            &embed_id,
            r#"window.dispatchEvent(new Event("resize"))"#,
        );
        emit_vscode_event(
            app,
            binding,
            &json!({ "type": "popout", "poppedOut": false, "embed": embed_id }),
        );
        Ok(embed_id)
    }

    fn focus_popout(&self, app: &AppHandle, binding: &str) -> DesktopResult<()> {
        let label = self
            .bindings
            .lock()
            .ok()
            .and_then(|map| map.get(binding).and_then(|e| e.popout_label.clone()));
        if let Some(label) = label
            && let Some(win) = app.get_webview_window(&label)
        {
            let _ = win.show();
            win.set_focus()?;
        }
        Ok(())
    }

    fn run_action(
        &self,
        app: &AppHandle,
        embeds: &EmbedManager,
        binding: &str,
        action: &str,
    ) -> DesktopResult<()> {
        let info = self.bindings.lock().ok().and_then(|mut map| {
            let entry = map.get_mut(binding)?;
            if action == "reload" {
                entry.sidebar_collapsed_once = false;
                entry.loaded_state = LoadState::Loading;
            }
            Some((
                entry.embed_id.clone(),
                entry.directory.clone(),
                entry.server_id.clone(),
                entry.popout_label.clone(),
            ))
        });

        let Some((embed_id, directory, server_id, pop_label)) = info else {
            return Ok(());
        };

        match action {
            "reload" => {
                if !self.has_other_binding(&directory, server_id.as_deref(), binding) {
                    self.bridge
                        .mark_folder_opening(&directory, server_id.as_deref());
                }
                if let Some(label) = pop_label {
                    if let Some(win) = app.get_webview_window(&label) {
                        let _ = win.eval("window.location.reload()");
                    }
                } else {
                    embeds.eval(app, &embed_id, "window.location.reload()")?;
                }
            }
            "focus" => {
                if let Some(label) = pop_label {
                    if let Some(win) = app.get_webview_window(&label) {
                        let _ = win.set_focus();
                    }
                } else {
                    embeds.focus(app, &embed_id)?;
                }
            }
            "toggleSidebar" => {
                let script = r#"window.dispatchEvent(new KeyboardEvent("keydown", { key: "b", code: "KeyB", metaKey: navigator.platform.includes("Mac"), ctrlKey: !navigator.platform.includes("Mac"), bubbles: true }))"#;
                eval_target(app, embeds, &embed_id, pop_label.as_deref(), script)?;
            }
            "quickOpen" => {
                let script = r#"window.dispatchEvent(new KeyboardEvent("keydown", { key: "p", code: "KeyP", metaKey: navigator.platform.includes("Mac"), ctrlKey: !navigator.platform.includes("Mac"), bubbles: true }))"#;
                eval_target(app, embeds, &embed_id, pop_label.as_deref(), script)?;
            }
            "save" => {
                let script = r#"window.dispatchEvent(new KeyboardEvent("keydown", { key: "s", code: "KeyS", metaKey: navigator.platform.includes("Mac"), ctrlKey: !navigator.platform.includes("Mac"), bubbles: true }))"#;
                eval_target(app, embeds, &embed_id, pop_label.as_deref(), script)?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn set_theme(&self, app: &AppHandle, theme: &str) {
        let changed = self.theme.write().is_ok_and(|mut guard| {
            if *guard == theme {
                false
            } else {
                theme.clone_into(&mut guard);
                true
            }
        });
        if !changed {
            return;
        }

        let has_local = self.local_server.lock().await.is_some();
        if has_local {
            write_minimal_editor_settings(&server_data_dir(), Some(theme));
        }

        let bg = theme_background_color(theme);
        let popouts: Vec<String> = self
            .bindings
            .lock()
            .ok()
            .map(|map| {
                map.values()
                    .filter_map(|e| e.popout_label.clone())
                    .collect()
            })
            .unwrap_or_default();

        for label in popouts {
            if let Some(win) = app.get_webview_window(&label) {
                let _ = win.set_background_color(Some(bg));
            }
        }

        self.bridge.broadcast_theme(theme);
    }

    fn close(&self, app: &AppHandle, embeds: &EmbedManager, binding: &str) -> DesktopResult<()> {
        let removed = self
            .bindings
            .lock()
            .ok()
            .and_then(|mut map| map.remove(binding));
        if let Some(entry) = removed {
            if !self.has_other_binding(&entry.directory, entry.server_id.as_deref(), binding) {
                self.bridge
                    .mark_folder_closed(&entry.directory, entry.server_id.as_deref());
            }
            if let Some(label) = entry.popout_label
                && let Some(win) = app.get_webview_window(&label)
            {
                let _ = win.close();
            }
            embeds.destroy(app, &entry.embed_id)?;
        }
        Ok(())
    }

    fn current_theme(&self) -> String {
        self.theme
            .read()
            .map_or_else(|_| "dark".to_owned(), |g| g.clone())
    }

    fn has_other_binding(
        &self,
        directory: &str,
        server_id: Option<&str>,
        exclude_binding: &str,
    ) -> bool {
        let target = normalize_bridge_scope(directory, server_id);
        self.bindings.lock().is_ok_and(|map| {
            map.iter().any(|(key, entry)| {
                key != exclude_binding
                    && normalize_bridge_scope(&entry.directory, entry.server_id.as_deref())
                        == target
            })
        })
    }
}

impl Default for VsCodeHost {
    fn default() -> Self {
        Self::new()
    }
}

fn eval_target(
    app: &AppHandle,
    embeds: &EmbedManager,
    embed_id: &str,
    pop_label: Option<&str>,
    script: &str,
) -> DesktopResult<()> {
    if let Some(label) = pop_label {
        if let Some(win) = app.get_webview_window(label) {
            let _ = win.eval(script);
        }
    } else {
        embeds.eval(app, embed_id, script)?;
    }
    Ok(())
}

fn emit_vscode_event(app: &AppHandle, binding: &str, event: &Value) {
    let payload = json!({
        "_tag": "PluginEvent",
        "ipc": "vscode.pane",
        "name": "event",
        "data": {
            "binding": binding,
            "event": event,
        }
    });
    if let Err(err) = app.emit_to("main", "desktop-event", payload) {
        warn!("failed emitting vscode event: {err}");
    }
}

fn emit_vscode_error(app: &AppHandle, binding: &str, err: &DesktopError) {
    let (code, message) = match err {
        DesktopError::Plugin { code, message } => (
            if code == "not_found" {
                "not_found"
            } else {
                "failed"
            },
            message.clone(),
        ),
        other => ("failed", other.to_string()),
    };
    emit_vscode_event(
        app,
        binding,
        &json!({ "type": "error", "code": code, "message": message }),
    );
}

fn emit_to_matching_server(
    app: &AppHandle,
    bindings: &Arc<std::sync::Mutex<HashMap<String, BindingState>>>,
    server_id: Option<&str>,
    event: &Value,
) {
    let matching: Vec<String> = bindings
        .lock()
        .ok()
        .map(|map| {
            map.iter()
                .filter(|(_, entry)| entry.server_id.as_deref() == server_id)
                .map(|(k, _)| k.clone())
                .collect()
        })
        .unwrap_or_default();
    for binding in matching {
        emit_vscode_event(app, &binding, event);
    }
}

fn normalize_server_id(server_id: Option<&str>) -> Option<String> {
    let trimmed = server_id?.trim();
    if trimmed.is_empty() || trimmed == "local" {
        return None;
    }
    Some(trimmed.to_owned())
}

fn theme_background_color(theme: &str) -> Color {
    if theme == "light" {
        Color(255, 255, 255, 255)
    } else {
        Color(31, 31, 31, 255)
    }
}

fn generate_hex_token() -> String {
    let mut bytes = [0_u8; 16];
    rand::rng().fill(&mut bytes);
    hex::encode(bytes)
}

fn build_vscode_command(binary: &Path, args: &[String]) -> Command {
    if cfg!(windows)
        && binary
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
    {
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/d", "/s", "/c"]);
        cmd.arg(binary);
        cmd.args(args);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        return cmd;
    }

    let mut cmd = Command::new(binary);
    cmd.args(args);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    cmd
}

fn find_vscode_binary() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if cfg!(target_os = "macos") {
        candidates.push(PathBuf::from(
            "/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code",
        ));
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            candidates.push(
                home.join("Applications/Visual Studio Code.app/Contents/Resources/app/bin/code"),
            );
        }
        candidates.push(PathBuf::from("/usr/local/bin/code"));
        candidates.push(PathBuf::from("/opt/homebrew/bin/code"));
    } else if cfg!(target_os = "windows") {
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            candidates.push(local_app_data.join("Programs/Microsoft VS Code/bin/code-tunnel.exe"));
            candidates.push(local_app_data.join("Programs/Microsoft VS Code/bin/code.cmd"));
        }
        let program_files = std::env::var_os("ProgramFiles")
            .map_or_else(|| PathBuf::from(r"C:\Program Files"), PathBuf::from);
        candidates.push(program_files.join("Microsoft VS Code/bin/code-tunnel.exe"));
        candidates.push(program_files.join("Microsoft VS Code/bin/code.cmd"));
    } else {
        candidates.push(PathBuf::from("/usr/bin/code"));
        candidates.push(PathBuf::from("/usr/share/code/bin/code"));
        candidates.push(PathBuf::from("/snap/bin/code"));
    }

    for candidate in candidates {
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    let path_var = std::env::var_os("PATH")?;
    let bin_names: &[&str] = if cfg!(windows) {
        &["code-tunnel.exe", "code.cmd"]
    } else {
        &["code"]
    };
    for bin_name in bin_names {
        for dir in std::env::split_paths(&path_var) {
            let full = dir.join(bin_name);
            if full.is_file() {
                return Some(full);
            }
        }
    }
    None
}

async fn wait_for_serve_web_origin(
    child: &mut Child,
    timeout: Duration,
    on_downloading: Arc<dyn Fn() + Send + Sync>,
) -> DesktopResult<String> {
    let output_buf: Arc<std::sync::Mutex<String>> = Arc::new(std::sync::Mutex::new(String::new()));
    let (tx, mut rx) = oneshot::channel::<String>();
    let tx_slot: Arc<std::sync::Mutex<Option<oneshot::Sender<String>>>> =
        Arc::new(std::sync::Mutex::new(Some(tx)));

    if let Some(stdout) = child.stdout.take() {
        spawn_serve_web_reader(
            stdout,
            Arc::clone(&output_buf),
            Arc::clone(&tx_slot),
            Arc::clone(&on_downloading),
        );
    }
    if let Some(stderr) = child.stderr.take() {
        spawn_serve_web_reader(
            stderr,
            Arc::clone(&output_buf),
            Arc::clone(&tx_slot),
            on_downloading,
        );
    }

    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Ok(origin) = rx.try_recv() {
            return Ok(origin);
        }
        if let Ok(Some(status)) = child.try_wait() {
            // Allow reader tasks a brief moment to flush remaining bytes.
            tokio::time::sleep(Duration::from_millis(40)).await;
            if let Ok(origin) = rx.try_recv() {
                return Ok(origin);
            }
            let detail = tail_output(&output_buf);
            let msg = if detail.is_empty() {
                format!("VS Code serve-web exited unexpectedly ({status})")
            } else {
                detail
            };
            return Err(DesktopError::Plugin {
                code: "failed".into(),
                message: msg,
            });
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            let _ = child.start_kill();
            let _ = child.wait().await;
            let detail = tail_output(&output_buf);
            let msg = if detail.is_empty() {
                "Timed out waiting for VS Code serve-web to start".into()
            } else {
                detail
            };
            return Err(DesktopError::Plugin {
                code: "failed".into(),
                message: msg,
            });
        }

        let remaining = deadline
            .saturating_duration_since(now)
            .min(Duration::from_millis(120));
        tokio::select! {
            res = &mut rx => {
                if let Ok(origin) = res {
                    return Ok(origin);
                }
            }
            () = tokio::time::sleep(remaining) => {}
        }
    }
}

fn spawn_serve_web_reader<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
    mut reader: R,
    output_buf: Arc<std::sync::Mutex<String>>,
    tx_slot: Arc<std::sync::Mutex<Option<oneshot::Sender<String>>>>,
    on_downloading: Arc<dyn Fn() + Send + Sync>,
) {
    tokio::spawn(async move {
        let mut buf = [0_u8; 2048];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let chunk = String::from_utf8_lossy(&buf[..n]);
                    debug!(output = %chunk.trim(), "code serve-web output");
                    if chunk.contains("Downloading server") {
                        on_downloading();
                    }
                    let found_origin = {
                        if let Ok(mut acc) = output_buf.lock() {
                            acc.push_str(&chunk);
                            if acc.len() > 8192 {
                                let drain_to = acc.len() - 4096;
                                if let Some(idx) = acc
                                    .char_indices()
                                    .find(|(i, _)| *i >= drain_to)
                                    .map(|(i, _)| i)
                                {
                                    acc.drain(..idx);
                                }
                            }
                            extract_loopback_http_origin(&acc)
                        } else {
                            None
                        }
                    };
                    if let Some(origin) = found_origin
                        && let Ok(mut slot) = tx_slot.lock()
                        && let Some(tx) = slot.take()
                    {
                        let _ = tx.send(origin);
                    }
                }
            }
        }
    });
}

fn tail_output(buf: &Arc<std::sync::Mutex<String>>) -> String {
    let Ok(guard) = buf.lock() else {
        return String::new();
    };
    let trimmed = guard.trim();
    if trimmed.len() <= 500 {
        return trimmed.to_owned();
    }
    let start = trimmed.len() - 500;
    let boundary = trimmed
        .char_indices()
        .find(|(i, _)| *i >= start)
        .map_or(0, |(i, _)| i);
    trimmed[boundary..].to_owned()
}

fn extract_loopback_http_origin(text: &str) -> Option<String> {
    let needle = "http://127.0.0.1:";
    let idx = text.find(needle)?;
    let rest = &text[idx + needle.len()..];
    let port_digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if port_digits.is_empty() {
        return None;
    }
    let port: u16 = port_digits.parse().ok()?;
    Some(format!("http://127.0.0.1:{port}"))
}

async fn allocate_loopback_port() -> DesktopResult<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    Ok(listener.local_addr()?.port())
}

async fn wait_for_tcp_port(port: u16, timeout: Duration, child: &mut Child) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(_)) = child.try_wait() {
            return false;
        }
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    false
}

fn preferred_remote_proxy_port(server_key: &str) -> u16 {
    let mut hash: u32 = 0;
    for byte in server_key.as_bytes() {
        hash = hash.wrapping_mul(31).wrapping_add(u32::from(*byte));
    }
    let offset = u16::try_from(hash % u32::from(REMOTE_PROXY_PORT_SPAN)).unwrap_or(0);
    REMOTE_PROXY_PORT_BASE + offset
}

fn resolve_remote_directory(directory: &str, home: &str) -> String {
    let trimmed = directory.trim();
    if trimmed.is_empty() || trimmed == "~" {
        return home.to_owned();
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return format!("{}/{}", home.trim_end_matches('/'), rest);
    }
    trimmed.to_owned()
}

fn resolve_workspace_file(directory: &str, file: &str, server_id: Option<&str>) -> String {
    if server_id.is_some() {
        let clean = file.replace('\\', "/");
        if clean.starts_with('/') {
            return clean;
        }
        return format!(
            "{}/{}",
            directory.replace('\\', "/").trim_end_matches('/'),
            clean
        );
    }
    if Path::new(file).is_absolute() {
        file.to_owned()
    } else {
        Path::new(directory)
            .join(file)
            .to_string_lossy()
            .into_owned()
    }
}

fn build_vscode_url(
    origin: &str,
    token: &str,
    directory: &str,
    server_id: Option<&str>,
    file: Option<&str>,
) -> String {
    let Ok(mut url) = url::Url::parse(origin) else {
        return origin.to_owned();
    };
    let host = url.host_str().unwrap_or("127.0.0.1").to_owned();
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("tkn", token);
        let folder_param = format_vscode_folder_param(directory, server_id);
        pairs.append_pair("folder", &folder_param);
        if let Some(file_path) = file {
            let abs = resolve_workspace_file(directory, file_path, server_id);
            let posix = abs.replace('\\', "/");
            let normalized = if posix.starts_with('/') {
                posix
            } else {
                format!("/{posix}")
            };
            let remote_uri = format!("vscode-remote://{host}{port}{normalized}");
            let payload = json!([["openFile", remote_uri]]).to_string();
            pairs.append_pair("payload", &payload);
        }
    }
    url.to_string()
}

fn format_vscode_folder_param(directory: &str, server_id: Option<&str>) -> String {
    if server_id.is_some() {
        return directory.to_owned();
    }
    let clean = directory.strip_prefix(r"\\?\UNC\").map_or_else(
        || {
            directory
                .strip_prefix(r"\\?\")
                .unwrap_or(directory)
                .to_owned()
        },
        |rest| format!(r"\\{rest}"),
    );
    // Windows drive paths (`C:\Users\foo`) need forward slashes and a leading slash for VS Code Web (`?folder=/C:/Users/foo`).
    let bytes = clean.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return format!("/{}", clean.replace('\\', "/"));
    }
    clean
}

fn build_ssh_exec_args(conn: &SshLiveConnection) -> Vec<String> {
    let mut out = if cfg!(unix) {
        if let Some(ctrl) = &conn.control_path {
            vec![
                "-o".into(),
                "ControlMaster=no".into(),
                "-o".into(),
                "ControlPersist=no".into(),
                "-o".into(),
                format!("ControlPath={}", ctrl.to_string_lossy()),
            ]
        } else {
            vec![
                "-o".into(),
                "ControlMaster=no".into(),
                "-o".into(),
                "ControlPersist=no".into(),
                "-o".into(),
                "BatchMode=yes".into(),
            ]
        }
    } else {
        vec!["-o".into(), "BatchMode=yes".into()]
    };

    let mut i = 0;
    while i < conn.ssh_args.len() {
        let arg = &conn.ssh_args[i];
        if arg.starts_with("ControlMaster=")
            || arg.starts_with("ControlPersist=")
            || arg.starts_with("ControlPath=")
        {
            i += 1;
            continue;
        }
        if arg == "-o"
            && let Some(next) = conn.ssh_args.get(i + 1)
            && (next.starts_with("ControlMaster=")
                || next.starts_with("ControlPersist=")
                || next.starts_with("ControlPath="))
        {
            i += 2;
            continue;
        }
        out.push(arg.clone());
        i += 1;
    }

    out
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn build_remote_setup_script(server_key: &str, bridge_token: &str, settings_json: &str) -> String {
    let b64 = base64::engine::general_purpose::STANDARD;
    let pkg_b64 = b64.encode(EXTENSION_PACKAGE_JSON.as_bytes());
    let ext_b64 = b64.encode(EXTENSION_JS.as_bytes());
    let settings_b64 = b64.encode(settings_json.as_bytes());

    let lines = [
        "set -eu".to_owned(),
        "b64dec() {".to_owned(),
        "  if printf 'QQ==' | base64 -d >/dev/null 2>&1; then base64 -d; else base64 -D; fi".to_owned(),
        "}".to_owned(),
        "has_serve_web() {".to_owned(),
        r#"  [ -n "${1:-}" ] && [ -x "$1" ] && "$1" serve-web --help >/dev/null 2>&1"#.to_owned(),
        "}".to_owned(),
        r#"CODE_BIN="""#.to_owned(),
        r#"if command -v code >/dev/null 2>&1; then CANDIDATE=$(command -v code); if has_serve_web "$CANDIDATE"; then CODE_BIN="$CANDIDATE"; fi; fi"#.to_owned(),
        r#"if [ -z "$CODE_BIN" ] && has_serve_web "$HOME/.pigu/bin/code"; then CODE_BIN="$HOME/.pigu/bin/code"; fi"#.to_owned(),
        r#"if [ -z "$CODE_BIN" ] && has_serve_web "/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code"; then CODE_BIN="/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code"; fi"#.to_owned(),
        r#"if [ -z "$CODE_BIN" ]; then"#.to_owned(),
        r#"  echo "PIGU_PHASE=downloading""#.to_owned(),
        "  OS=$(uname -s)".to_owned(),
        "  ARCH=$(uname -m)".to_owned(),
        r#"  mkdir -p "$HOME/.pigu/bin""#.to_owned(),
        r#"  TMP_DIR=$(mktemp -d "${TMPDIR:-/tmp}/pigu-code-cli.XXXXXX")"#.to_owned(),
        r#"  cleanup_tmp() { rm -rf "$TMP_DIR"; }"#.to_owned(),
        "  trap cleanup_tmp EXIT".to_owned(),
        r#"  if [ "$OS" = "Linux" ]; then"#.to_owned(),
        r#"    case "$ARCH" in"#.to_owned(),
        r#"      x86_64|amd64) CLI_OS="cli-alpine-x64" ;;"#.to_owned(),
        r#"      aarch64|arm64) CLI_OS="cli-alpine-arm64" ;;"#.to_owned(),
        r#"      *) echo "Unsupported Linux architecture: $ARCH" >&2; exit 1 ;;"#.to_owned(),
        "    esac".to_owned(),
        r#"    URL="https://code.visualstudio.com/sha/download?build=stable&os=$CLI_OS""#.to_owned(),
        r#"    if command -v curl >/dev/null 2>&1; then curl -fsSL "$URL" -o "$TMP_DIR/cli.tar.gz"; elif command -v wget >/dev/null 2>&1; then wget -qO "$TMP_DIR/cli.tar.gz" "$URL"; else echo "Neither curl nor wget is installed on the remote server" >&2; exit 1; fi"#.to_owned(),
        r#"    tar -xzf "$TMP_DIR/cli.tar.gz" -C "$TMP_DIR""#.to_owned(),
        r#"    mv "$TMP_DIR/code" "$HOME/.pigu/bin/code""#.to_owned(),
        r#"    chmod +x "$HOME/.pigu/bin/code""#.to_owned(),
        r#"    CODE_BIN="$HOME/.pigu/bin/code""#.to_owned(),
        r#"  elif [ "$OS" = "Darwin" ]; then"#.to_owned(),
        r#"    case "$ARCH" in"#.to_owned(),
        r#"      arm64) CLI_OS="cli-darwin-arm64" ;;"#.to_owned(),
        r#"      x86_64) CLI_OS="cli-darwin-x64" ;;"#.to_owned(),
        r#"      *) echo "Unsupported macOS architecture: $ARCH" >&2; exit 1 ;;"#.to_owned(),
        "    esac".to_owned(),
        r#"    URL="https://code.visualstudio.com/sha/download?build=stable&os=$CLI_OS""#.to_owned(),
        r#"    if command -v curl >/dev/null 2>&1; then curl -fsSL "$URL" -o "$TMP_DIR/cli.zip"; elif command -v wget >/dev/null 2>&1; then wget -qO "$TMP_DIR/cli.zip" "$URL"; else echo "Neither curl nor wget is installed on the remote server" >&2; exit 1; fi"#.to_owned(),
        r#"    unzip -oq "$TMP_DIR/cli.zip" -d "$TMP_DIR""#.to_owned(),
        r#"    mv "$TMP_DIR/code" "$HOME/.pigu/bin/code""#.to_owned(),
        r#"    chmod +x "$HOME/.pigu/bin/code""#.to_owned(),
        r#"    CODE_BIN="$HOME/.pigu/bin/code""#.to_owned(),
        "  else".to_owned(),
        r#"    echo "Unsupported remote OS for embedded VS Code: $OS" >&2"#.to_owned(),
        "    exit 1".to_owned(),
        "  fi".to_owned(),
        "fi".to_owned(),
        r#"DATA_DIR="$HOME/.pigu/vscode-web-server""#.to_owned(),
        format!(r#"EXT_DIR="$DATA_DIR/extensions/{EXTENSION_DIR_NAME}""#),
        r#"mkdir -p "$DATA_DIR/data/Machine" "$EXT_DIR""#.to_owned(),
        r#"chmod 700 "$DATA_DIR""#.to_owned(),
        r#"SETTINGS_FILE="$DATA_DIR/data/Machine/settings.json""#.to_owned(),
        format!("NEW_SETTINGS=$(printf '%s' {} | b64dec)", shell_quote(&settings_b64)),
        r#"if [ -f "$SETTINGS_FILE" ] && command -v python3 >/dev/null 2>&1; then"#.to_owned(),
        r#"  python3 -c 'import json,sys; p=sys.argv[1]; n=json.loads(sys.argv[2]); prev=json.load(open(p)); prev=prev if isinstance(prev,dict) else {}; prev.update(n); json.dump(prev,open(p,"w"),indent=2)' "$SETTINGS_FILE" "$NEW_SETTINGS" 2>/dev/null || printf '%s' "$NEW_SETTINGS" > "$SETTINGS_FILE""#.to_owned(),
        "else".to_owned(),
        r#"  printf '%s' "$NEW_SETTINGS" > "$SETTINGS_FILE""#.to_owned(),
        "fi".to_owned(),
        format!(r#"printf '%s' {} | b64dec > "$EXT_DIR/package.json""#, shell_quote(&pkg_b64)),
        format!(r#"printf '%s' {} | b64dec > "$EXT_DIR/extension.js""#, shell_quote(&ext_b64)),
        r#"PORTS="""#.to_owned(),
        "if command -v python3 >/dev/null 2>&1; then".to_owned(),
        r#"  PORTS=$(python3 -c 'import socket; s1=socket.socket(); s1.bind(("127.0.0.1",0)); p1=s1.getsockname()[1]; s2=socket.socket(); s2.bind(("127.0.0.1",0)); p2=s2.getsockname()[1]; s1.close(); s2.close(); print(f"{p1} {p2}")')"#.to_owned(),
        "elif command -v node >/dev/null 2>&1; then".to_owned(),
        r#"  PORTS=$(node -e 'const net=require("net"); const a=net.createServer(), b=net.createServer(); a.listen(0,"127.0.0.1",()=>b.listen(0,"127.0.0.1",()=>{console.log(a.address().port+" "+b.address().port);a.close();b.close();}));')"#.to_owned(),
        "else".to_owned(),
        r#"  PORTS="48851 48852""#.to_owned(),
        "fi".to_owned(),
        r#"REMOTE_WEB_PORT=$(printf "%s" "$PORTS" | awk '{print $1}')"#.to_owned(),
        r#"REMOTE_BRIDGE_PORT=$(printf "%s" "$PORTS" | awk '{print $2}')"#.to_owned(),
        r#"(umask 077; cat > "$DATA_DIR/bridge.json" <<EOF"#.to_owned(),
        "{".to_owned(),
        r#"  "origin": "http://127.0.0.1:${REMOTE_BRIDGE_PORT}","#.to_owned(),
        format!(r#"  "token": "{bridge_token}","#),
        format!(r#"  "serverID": "{server_key}""#),
        "}".to_owned(),
        "EOF".to_owned(),
        ")".to_owned(),
        r#"chmod 600 "$DATA_DIR/bridge.json""#.to_owned(),
        r#"EXT_REG="$DATA_DIR/extensions/extensions.json""#.to_owned(),
        "NEW_EXT_ENTRY=$(cat <<EOF".to_owned(),
        "  {".to_owned(),
        format!(r#"    "identifier": {{ "id": "{EXTENSION_ID}" }},"#),
        format!(r#"    "version": "{EXTENSION_VERSION}","#),
        r#"    "location": { "\$mid": 1, "path": "$EXT_DIR", "scheme": "file" },"#.to_owned(),
        format!(r#"    "relativeLocation": "{EXTENSION_DIR_NAME}","#),
        r#"    "metadata": { "installedTimestamp": 1700000000000, "pinned": false, "source": "vsix" }"#.to_owned(),
        "  }".to_owned(),
        "EOF".to_owned(),
        ")".to_owned(),
        r#"if [ -f "$EXT_REG" ] && command -v python3 >/dev/null 2>&1; then"#.to_owned(),
        format!(
            r#"  python3 -c 'import json,sys; p=sys.argv[1]; e=json.loads(sys.argv[2]); eid=sys.argv[3]; cur=json.load(open(p)); cur=[x for x in cur if not (isinstance(x,dict) and isinstance(x.get("identifier"),dict) and x["identifier"].get("id")==eid)] if isinstance(cur,list) else []; cur.append(e); json.dump(cur,open(p,"w"),indent=2)' "$EXT_REG" "$NEW_EXT_ENTRY" {} 2>/dev/null || printf '[\n%s\n]\n' "$NEW_EXT_ENTRY" > "$EXT_REG""#,
            shell_quote(EXTENSION_ID)
        ),
        "else".to_owned(),
        r#"  printf '[\n%s\n]\n' "$NEW_EXT_ENTRY" > "$EXT_REG""#.to_owned(),
        "fi".to_owned(),
        r#"esc_json() { printf "%s" "$1" | sed 's/\\/\\\\/g; s/"/\\"/g'; }"#.to_owned(),
        r#"printf 'PIGU_VSCODE_READY={"codeBin":"%s","remoteWebPort":%s,"remoteBridgePort":%s,"home":"%s"}\n' "$(esc_json "$CODE_BIN")" "$REMOTE_WEB_PORT" "$REMOTE_BRIDGE_PORT" "$(esc_json "$HOME")""#.to_owned(),
    ];

    lines.join("\n")
}

fn build_remote_serve_command(
    code_bin: &str,
    remote_web_port: u16,
    web_token: &str,
    bridge_token: &str,
    remote_data_dir: &str,
) -> String {
    let bridge_file = format!("{remote_data_dir}/bridge.json");
    [
        format!("BRIDGE_FILE={};", shell_quote(&bridge_file)),
        format!("BRIDGE_TOKEN={};", shell_quote(bridge_token)),
        "exec 3<&0;".to_owned(),
        format!("{} serve-web", shell_quote(code_bin)),
        "--host 127.0.0.1".to_owned(),
        format!("--port {remote_web_port}"),
        format!("--connection-token {}", shell_quote(web_token)),
        "--accept-server-license-terms".to_owned(),
        "--disable-telemetry".to_owned(),
        format!("--server-data-dir {}", shell_quote(remote_data_dir)),
        "</dev/null 3<&- &".to_owned(),
        "PID=$!;".to_owned(),
        r#"trap 'kill $PID $WATCH 2>/dev/null || true; if [ -f "$BRIDGE_FILE" ] && grep -Fq "$BRIDGE_TOKEN" "$BRIDGE_FILE" 2>/dev/null; then rm -f "$BRIDGE_FILE"; fi' EXIT INT TERM HUP;"#.to_owned(),
        "(cat <&3 >/dev/null 2>&1; kill $PID 2>/dev/null || true) & WATCH=$!;".to_owned(),
        "exec 3<&-;".to_owned(),
        "wait $PID; CODE=$?;".to_owned(),
        "kill $WATCH 2>/dev/null || true;".to_owned(),
        "exit $CODE".to_owned(),
    ]
    .join(" ")
}

async fn run_remote_setup(
    conn: &SshLiveConnection,
    server_key: &str,
    bridge_token: &str,
    settings_json: &str,
    on_downloading: Arc<dyn Fn() + Send + Sync>,
) -> DesktopResult<RemoteSetupResult> {
    let mut ssh_args = build_ssh_exec_args(conn);
    ssh_args.push(conn.host.clone());
    ssh_args.push("sh -s".to_owned());

    let script = build_remote_setup_script(server_key, bridge_token, settings_json);

    let mut cmd = Command::new(ssh_executable());
    cmd.args(&ssh_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    let mut child = cmd.spawn().map_err(|err| DesktopError::Plugin {
        code: "failed".into(),
        message: format!("failed spawning SSH setup for VS Code: {err}"),
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        let script_bytes = format!("{script}\n").into_bytes();
        tokio::spawn(async move {
            let _ = stdin.write_all(&script_bytes).await;
            let _ = stdin.shutdown().await;
        });
    }

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_task = tokio::spawn(async move {
        let mut out = String::new();
        if let Some(mut reader) = stdout_pipe {
            let mut buf = [0_u8; 2048];
            while let Ok(n) = reader.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let text = String::from_utf8_lossy(&buf[..n]);
                if text.contains("PIGU_PHASE=downloading") {
                    on_downloading();
                }
                out.push_str(&text);
            }
        }
        out
    });

    let stderr_task = tokio::spawn(async move {
        let mut out = String::new();
        if let Some(mut reader) = stderr_pipe {
            let _ = reader.read_to_string(&mut out).await;
        }
        out
    });

    let status = match tokio::time::timeout(REMOTE_SETUP_TIMEOUT, child.wait()).await {
        Ok(Ok(s)) => s,
        Ok(Err(err)) => {
            return Err(DesktopError::Plugin {
                code: "failed".into(),
                message: format!("remote VS Code setup failed: {err}"),
            });
        }
        Err(_) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err(DesktopError::Plugin {
                code: "failed".into(),
                message: "Timed out preparing VS Code CLI on the remote SSH server".into(),
            });
        }
    };

    let stdout = stdout_task.await.unwrap_or_default();
    let stderr = stderr_task.await.unwrap_or_default();

    if status.success()
        && let Some(line) = stdout
            .lines()
            .map(str::trim)
            .find(|l| l.starts_with("PIGU_VSCODE_READY="))
        && let Ok(parsed) =
            serde_json::from_str::<RemoteSetupResult>(&line["PIGU_VSCODE_READY=".len()..])
    {
        return Ok(parsed);
    }

    let detail = [stderr.trim(), stdout.trim()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let msg = if detail.is_empty() {
        format!("Failed to prepare remote VS Code server ({status})")
    } else {
        detail
            .chars()
            .rev()
            .take(600)
            .collect::<String>()
            .chars()
            .rev()
            .collect()
    };
    Err(DesktopError::Plugin {
        code: "failed".into(),
        message: msg,
    })
}

fn patch_vscode_html(html: &str, theme: &str) -> String {
    let mut patched = patch_workbench_meta(html, theme);
    patched = strip_external_nls_script(&patched);
    if let Some(idx) = patched.rfind("</head>") {
        patched.insert_str(idx, MINIMAL_EDITOR_STYLE);
    }
    patched
}

fn strip_external_nls_script(html: &str) -> String {
    let needle = "https://www.vscode-unpkg.net/nls/";
    let Some(idx) = html.find(needle) else {
        return html.to_owned();
    };
    let Some(end_quote) = html[idx..].find('"') else {
        return html.to_owned();
    };
    let mut out = String::with_capacity(html.len());
    out.push_str(&html[..idx]);
    out.push_str(&html[idx + end_quote..]);
    out
}

fn patch_workbench_meta(html: &str, theme: &str) -> String {
    let marker = r#"id="vscode-workbench-web-configuration" data-settings=""#;
    let Some(start) = html.find(marker) else {
        return html.to_owned();
    };
    let attr_start = start + marker.len();
    let Some(rel_end) = html[attr_start..].find('"') else {
        return html.to_owned();
    };
    let attr_end = attr_start + rel_end;
    let decoded = decode_html_attr(&html[attr_start..attr_end]);

    let Ok(mut config) = serde_json::from_str::<Value>(&decoded) else {
        return html.to_owned();
    };
    let Some(obj) = config.as_object_mut() else {
        return html.to_owned();
    };

    obj.insert("enableWorkspaceTrust".into(), Value::Bool(false));
    let defaults = obj
        .entry("configurationDefaults")
        .or_insert_with(|| json!({}));
    if let Some(map) = defaults.as_object_mut() {
        for (k, v) in build_minimal_settings_value(Some(theme)) {
            map.insert(k, v);
        }
    }

    let Ok(serialized) = serde_json::to_string(&config) else {
        return html.to_owned();
    };
    let encoded = encode_html_attr(&serialized);
    let mut out = String::with_capacity(html.len() + encoded.len());
    out.push_str(&html[..attr_start]);
    out.push_str(&encoded);
    out.push_str(&html[attr_end..]);
    out
}

fn decode_html_attr(raw: &str) -> String {
    raw.replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn encode_html_attr(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn patches_vscode_workbench_meta_and_injects_style() {
        let raw = r#"<html><head><meta id="vscode-workbench-web-configuration" data-settings="{&quot;folderUri&quot;:&quot;file:///tmp&quot;}"></head><body></body></html>"#;
        let out = patch_vscode_html(raw, "light");
        assert!(out.contains("pigu-vscode-minimal"));
        assert!(out.contains("Default Light Modern"));
        assert!(out.contains("enableWorkspaceTrust"));
        assert!(out.contains("workbench.sideBar.location"));
    }

    #[test]
    fn extracts_serve_web_loopback_origin() {
        let out = "Web UI available at http://127.0.0.1:54321?tkn=abc\n";
        assert_eq!(
            extract_loopback_http_origin(out).as_deref(),
            Some("http://127.0.0.1:54321")
        );
    }

    #[test]
    fn resolves_remote_tilde_directories() {
        assert_eq!(resolve_remote_directory("~", "/home/lsy"), "/home/lsy");
        assert_eq!(
            resolve_remote_directory("~/work/app", "/home/lsy/"),
            "/home/lsy/work/app"
        );
        assert_eq!(
            resolve_remote_directory("/opt/repo", "/home/lsy"),
            "/opt/repo"
        );
    }

    #[test]
    fn normalizes_windows_local_folder_for_vscode_url() {
        assert_eq!(
            format_vscode_folder_param(r"C:\Users\al\pigu", None),
            "/C:/Users/al/pigu"
        );
        assert_eq!(
            format_vscode_folder_param(r"\\?\D:\work\repo", None),
            "/D:/work/repo"
        );
        assert_eq!(
            format_vscode_folder_param("/home/al/pigu", Some("ssh-1")),
            "/home/al/pigu"
        );
    }
}
