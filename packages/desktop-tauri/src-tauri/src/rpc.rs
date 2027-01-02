//! Complete Tauri command dispatcher implementing Pigu's desktop RPC contract.
//!
//! Maps every RPC tag defined under `packages/desktop/src/shared/ipc-rpc/` to native Rust
//! implementations (SQLite storage, sidecar proxy, OS file dialogs, clipboard, window controls,
//! native child webview embeds, and embedded VS Code).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
#[cfg(not(target_os = "android"))]
use std::process::{Child, Command, Stdio};
#[cfg(not(target_os = "android"))]
use std::sync::Arc;
use std::sync::Mutex;

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager, State};
#[cfg(not(target_os = "android"))]
use tauri_plugin_dialog::DialogExt;
#[cfg(not(any(target_os = "android", all(target_os = "macos", debug_assertions))))]
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;
#[cfg(not(target_os = "android"))]
use tracing::info;
use tracing::{debug, warn};
#[cfg(not(target_os = "android"))]
use uuid::Uuid;

use crate::AppState;
#[cfg(not(target_os = "android"))]
use crate::audio::MicStartInfo;
#[cfg(not(target_os = "android"))]
use crate::embeds::EmbedLayout;
use crate::error::{DesktopError, DesktopResult};
use crate::storage::{DesktopStorage, PluginEnableState, StorageNamespaceSnapshot};

#[cfg(target_os = "android")]
/// Placeholder microphone info returned on Android where desktop `cpal` capture is disabled.
#[derive(Debug, Serialize)]
pub(crate) struct MicStartInfo {
    #[serde(rename = "sampleRate")]
    pub(crate) sample_rate: u32,
    pub(crate) channels: u16,
}

const SHELL_PREFS_NAMESPACE: &str = "pigu.shell.dat";
const ZOOM_LEVEL_KEY: &str = "zoomLevel";
const FIRST_LAUNCH_DONE_KEY: &str = "firstLaunchCompleted";
#[cfg(not(target_os = "android"))]
pub(crate) const WINDOW_BOUNDS_KEY: &str = "windowBounds";
const DESKTOP_ZOOM_LEVELS: &[f64] = &[0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0];

/// Persisted main window geometry restored across desktop launches.
#[cfg(not(target_os = "android"))]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SavedWindowBounds {
    /// Logical window X coordinate.
    pub(crate) x: Option<f64>,
    /// Logical window Y coordinate.
    pub(crate) y: Option<f64>,
    /// Logical window width.
    pub(crate) width: f64,
    /// Logical window height.
    pub(crate) height: f64,
    /// Whether the window was maximized.
    #[serde(default)]
    pub(crate) maximized: bool,
}

#[cfg(not(target_os = "android"))]
pub(crate) fn load_saved_window_bounds(storage: &DesktopStorage) -> Option<SavedWindowBounds> {
    let raw = storage
        .items(SHELL_PREFS_NAMESPACE)
        .ok()?
        .items
        .get(WINDOW_BOUNDS_KEY)?
        .clone();
    let parsed: SavedWindowBounds = serde_json::from_str(&raw).ok()?;
    if parsed.width.is_finite()
        && parsed.height.is_finite()
        && parsed.width >= 420.0
        && parsed.height >= 360.0
        && parsed.width <= 4096.0
        && parsed.height <= 2400.0
    {
        Some(parsed)
    } else {
        None
    }
}

#[cfg(not(target_os = "android"))]
pub(crate) fn save_window_bounds(storage: &DesktopStorage, bounds: &SavedWindowBounds) {
    if let Ok(encoded) = serde_json::to_string(bounds) {
        let mut insert = HashMap::new();
        insert.insert(WINDOW_BOUNDS_KEY.to_owned(), encoded);
        let _ = storage.update(SHELL_PREFS_NAMESPACE, &insert, &[]);
    }
}

fn is_first_launch_pending(storage: &DesktopStorage) -> bool {
    let completed = storage
        .items(SHELL_PREFS_NAMESPACE)
        .ok()
        .and_then(|s| s.items.get(FIRST_LAUNCH_DONE_KEY).cloned())
        .is_some_and(|v| v == "true");
    if completed {
        return false;
    }
    let has_existing_global = storage
        .items("opencode.global.dat")
        .is_ok_and(|s| !s.items.is_empty());
    !has_existing_global
}

/// Initial payload fetched by the renderer bootstrap shim before mounting `DesktopApp`.
#[derive(Debug, Serialize)]
pub(crate) struct DesktopBootstrapResponse {
    /// Stable window identifier (`"main"`).
    #[serde(rename = "windowID")]
    pub(crate) window_id: String,
    /// Host desktop OS (`"macos"`, `"windows"`, or `"linux"`).
    pub(crate) platform: String,
    /// Mirrors `WindowBootstrap` from `packages/desktop/src/shared/window-bootstrap.ts`.
    pub(crate) bootstrap: WindowBootstrapInfo,
    /// Pre-hydrated storage namespaces so first render has theme/locale/settings immediately.
    pub(crate) storage: HashMap<String, StorageNamespaceSnapshot>,
    /// Persisted GUI plugin enable states.
    pub(crate) plugins: Vec<PluginEnableState>,
}

/// Window bootstrap metadata passed to the renderer before IPC opens.
#[derive(Debug, Serialize)]
pub(crate) struct WindowBootstrapInfo {
    /// Window ID.
    pub(crate) id: String,
    /// Whether first-launch onboarding still needs to run.
    #[serde(rename = "firstLaunchPending")]
    pub(crate) first_launch_pending: bool,
    /// Whether running as a packaged release bundle.
    pub(crate) packaged: bool,
}

/// In-memory session state for UI preferences, zoom, sleep blocker, and picked file tokens.
pub struct ShellSessionState {
    zoom_factor: Mutex<f64>,
    zoom_level: Mutex<f64>,
    pinch_zoom: Mutex<bool>,
    spellcheck: Mutex<bool>,
    picked_files: Mutex<HashMap<String, Vec<PathBuf>>>,
    sleep_blocker: Mutex<SleepBlocker>,
}

struct SleepBlocker {
    #[cfg(not(target_os = "android"))]
    child: Option<Child>,
}

impl SleepBlocker {
    fn new() -> Self {
        Self {
            #[cfg(not(target_os = "android"))]
            child: None,
        }
    }

    #[cfg(not(target_os = "android"))]
    fn is_running(&mut self) -> bool {
        if let Some(child) = self.child.as_mut() {
            match child.try_wait() {
                Ok(None) => return true,
                Ok(Some(_)) | Err(_) => {
                    self.child = None;
                }
            }
        }
        false
    }

    fn set_enabled(&mut self, enabled: bool) -> bool {
        #[cfg(target_os = "android")]
        {
            let _ = (self, enabled);
            false
        }
        #[cfg(not(target_os = "android"))]
        {
            if !enabled {
                let was_active = self.child.is_some();
                self.stop();
                if was_active {
                    info!("prevent-sleep blocker disabled");
                }
                return false;
            }

            if self.is_running() {
                return true;
            }

            self.child = spawn_prevent_sleep_child();
            let active = self.child.is_some();
            if active {
                info!("prevent-sleep blocker enabled");
            }
            active
        }
    }

    fn stop(&mut self) {
        #[cfg(not(target_os = "android"))]
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        #[cfg(target_os = "android")]
        let _ = self;
    }
}

impl Drop for SleepBlocker {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(not(target_os = "android"))]
fn spawn_prevent_sleep_child() -> Option<Child> {
    #[cfg(target_os = "macos")]
    {
        let pid = std::process::id().to_string();
        match Command::new("/usr/bin/caffeinate")
            .args(["-i", "-w", &pid])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => Some(child),
            Err(err) => {
                warn!("failed to spawn macOS caffeinate sleep blocker: {err}");
                None
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        Command::new("systemd-inhibit")
            .args([
                "--what=idle",
                "--who=Pigu",
                "--why=Mobile remote bot active",
                "--mode=block",
                "sleep",
                "infinity",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        // Calls Win32 SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) without unsafe
        // Rust code, then waits on stdin EOF so dropping/killing Pigu auto-releases sleep block.
        let script = r#"Add-Type -Namespace Pigu -Name Power -MemberDefinition '[DllImport("kernel32.dll")] public static extern uint SetThreadExecutionState(uint esFlags);'; [Pigu.Power]::SetThreadExecutionState(0x80000001) | Out-Null; [Console]::In.ReadLine() | Out-Null"#;
        match Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                script,
            ])
            .creation_flags(0x0800_0000)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => Some(child),
            Err(err) => {
                warn!("failed to spawn Windows prevent-sleep blocker: {err}");
                None
            }
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        None
    }
}

impl ShellSessionState {
    /// Creates default desktop shell session state, restoring persisted preferences from storage.
    #[must_use]
    pub fn load(storage: &DesktopStorage) -> Self {
        let initial_zoom = storage
            .items(SHELL_PREFS_NAMESPACE)
            .ok()
            .and_then(|snap| snap.items.get(ZOOM_LEVEL_KEY).cloned())
            .and_then(|raw| raw.parse::<f64>().ok())
            .filter(|val| val.is_finite())
            .map_or(1.0, snap_zoom_level);

        Self {
            zoom_factor: Mutex::new(initial_zoom),
            zoom_level: Mutex::new(initial_zoom),
            pinch_zoom: Mutex::new(false),
            spellcheck: Mutex::new(true),
            picked_files: Mutex::new(HashMap::new()),
            sleep_blocker: Mutex::new(SleepBlocker::new()),
        }
    }

    /// Returns the persisted zoom level to apply when the main webview mounts.
    #[cfg(not(target_os = "android"))]
    #[must_use]
    pub fn initial_zoom(&self) -> f64 {
        self.zoom_level.lock().map_or(1.0, |g| *g)
    }

    /// Authorizes a list of OS file paths under a one-time token for renderer reading and returns
    /// `(token, files_meta)` matching the `PickedFiles` RPC shape.
    #[cfg(not(target_os = "android"))]
    pub(crate) fn authorize_picked_files(
        &self,
        paths: Vec<PathBuf>,
    ) -> DesktopResult<(String, Vec<Value>)> {
        let token = Uuid::new_v4().to_string();
        let mut files_meta = Vec::with_capacity(paths.len());
        for p in &paths {
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_owned();
            let size = std::fs::metadata(p).map_or(0, |m| m.len());
            files_meta.push(json!({
                "path": p.to_string_lossy(),
                "name": name,
                "size": size,
            }));
        }

        let mut guard = self
            .picked_files
            .lock()
            .map_err(|_| DesktopError::Sidecar("picked files mutex poisoned".into()))?;
        guard.insert(token.clone(), paths);

        Ok((token, files_meta))
    }

    /// Releases any active OS sleep-blocker child process cleanly before app exit.
    pub fn shutdown(&self) {
        if let Ok(mut blocker) = self.sleep_blocker.lock() {
            blocker.stop();
        }
    }
}

/// Returns initial window metadata and pre-hydrated storage snapshots.
#[tauri::command]
// Tauri's `#[tauri::command]` extractor macro requires `AppHandle` and `State<'_, AppState>` by value.
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn desktop_bootstrap(
    app: AppHandle,
    state: State<'_, AppState>,
) -> DesktopResult<DesktopBootstrapResponse> {
    // Defensively sweep any stale child WebViews / overlays from a prior main-window page load
    // (e.g. browser-initiated reload or Cmd+R) so old embeds never remain painted over the new UI.
    crate::reset_main_window_surfaces(&app);
    let window_id = "main".to_owned();
    let namespaces = vec![
        "opencode.global.dat".to_owned(),
        "default.dat".to_owned(),
        format!("opencode.window.{window_id}.dat"),
    ];
    let storage = state.storage.snapshot_namespaces(&namespaces)?;
    let plugins = state.storage.plugin_states()?;

    let platform = if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    };

    let first_launch_pending = is_first_launch_pending(&state.storage);

    Ok(DesktopBootstrapResponse {
        window_id: window_id.clone(),
        platform: platform.to_owned(),
        bootstrap: WindowBootstrapInfo {
            id: window_id,
            first_launch_pending,
            packaged: !cfg!(debug_assertions),
        },
        storage,
        plugins,
    })
}

/// Starts a native OS window drag on the main window from a renderer titlebar drag region.
#[tauri::command]
// Tauri's `#[tauri::command]` extractor macro requires `AppHandle` by value; Android is a no-op.
#[allow(clippy::needless_pass_by_value)]
#[cfg_attr(target_os = "android", allow(clippy::unnecessary_wraps))]
pub(crate) fn desktop_start_dragging(app: AppHandle) -> DesktopResult<()> {
    #[cfg(not(target_os = "android"))]
    if let Some(win) = app.get_window("main-window") {
        win.start_dragging()?;
    }
    #[cfg(target_os = "android")]
    let _ = app;
    Ok(())
}

/// Toggles maximized state on the main window (standard macOS/Windows titlebar double-click).
#[tauri::command]
// Tauri's `#[tauri::command]` extractor macro requires `AppHandle` by value; Android is a no-op.
#[allow(clippy::needless_pass_by_value)]
#[cfg_attr(target_os = "android", allow(clippy::unnecessary_wraps))]
pub(crate) fn desktop_toggle_maximize(app: AppHandle) -> DesktopResult<()> {
    #[cfg(not(target_os = "android"))]
    if let Some(win) = app.get_window("main-window") {
        if win.is_maximized()? {
            win.unmaximize()?;
        } else {
            win.maximize()?;
        }
    }
    #[cfg(target_os = "android")]
    let _ = app;
    Ok(())
}

/// Logs renderer runtime errors and CSP violations to the Rust tracing stream for diagnostics.
#[tauri::command]
pub(crate) fn desktop_log(level: &str, message: &str) {
    match level {
        "error" => tracing::error!(target: "pigu_renderer", "{message}"),
        "warn" => tracing::warn!(target: "pigu_renderer", "{message}"),
        _ => debug!(target: "pigu_renderer", "{message}"),
    }
}

/// Starts native OS microphone recording for voice input in the composer.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) async fn desktop_mic_start(
    app: AppHandle,
    state: State<'_, AppState>,
    device_id: Option<String>,
) -> DesktopResult<MicStartInfo> {
    #[cfg(not(target_os = "android"))]
    {
        let audio = Arc::clone(&state.audio);
        tokio::task::spawn_blocking(move || audio.start(app, device_id))
            .await
            .map_err(|err| DesktopError::Sidecar(format!("mic start task failed: {err}")))?
    }
    #[cfg(target_os = "android")]
    {
        let _ = (app, state, device_id);
        Err(DesktopError::Plugin {
            code: "unavailable".into(),
            message: "native desktop microphone capture is unavailable on Android".into(),
        })
    }
}

/// Stops any active native OS microphone capture session.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) async fn desktop_mic_stop(state: State<'_, AppState>) -> DesktopResult<()> {
    #[cfg(not(target_os = "android"))]
    {
        let audio = Arc::clone(&state.audio);
        let _ = tokio::task::spawn_blocking(move || audio.stop()).await;
    }
    #[cfg(target_os = "android")]
    let _ = state;
    Ok(())
}

/// Displays a native OS desktop notification, honoring `silent` and tracking notification ID.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) async fn desktop_notify(
    app: AppHandle,
    title: String,
    body: Option<String>,
    silent: Option<bool>,
    notification_id: Option<String>,
) -> DesktopResult<()> {
    let clean_body = body.unwrap_or_default();
    let is_silent = silent.unwrap_or(false);
    let _ = notification_id;

    #[cfg(target_os = "android")]
    {
        let _ = (app, title, clean_body, is_silent);
        Ok(())
    }

    #[cfg(all(target_os = "macos", debug_assertions))]
    {
        let _ = app;
        run_macos_osascript_notification(&title, &clean_body, is_silent).await;
        debug!(title = %title, silent = is_silent, "macOS debug desktop notification sent via osascript");
        Ok(())
    }

    #[cfg(not(any(target_os = "android", all(target_os = "macos", debug_assertions))))]
    {
        let mut builder = app.notification().builder().title(&title);
        if !clean_body.is_empty() {
            builder = builder.body(&clean_body);
        }
        if !is_silent {
            builder = builder.sound("default");
        }

        match builder.show() {
            Ok(()) => {
                debug!(title = %title, silent = is_silent, "native desktop notification shown");
            }
            Err(err) => {
                warn!(error = %err, "tauri notification plugin failed; trying platform fallback");
                #[cfg(target_os = "macos")]
                run_macos_osascript_notification(&title, &clean_body, is_silent).await;
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
async fn run_macos_osascript_notification(title: &str, body: &str, silent: bool) {
    let sound_clause = if silent {
        ""
    } else {
        " sound name \"default\""
    };
    let script = format!(
        "display notification \"{}\" with title \"{}\"{sound_clause}",
        escape_applescript_string(body),
        escape_applescript_string(title),
    );
    let _ = tokio::process::Command::new("/usr/bin/osascript")
        .args(["-e", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

/// Unified desktop RPC command replacing Electron's `MessagePort` Effect RPC transport.
#[tauri::command]
// Grouped by RPC domain (App / Files / Window / Plugin) for readability even when multiple no-ops return Null/false.
#[allow(clippy::match_same_arms)]
pub(crate) async fn desktop_rpc(
    app: AppHandle,
    state: State<'_, AppState>,
    tag: String,
    payload: Option<Value>,
) -> DesktopResult<Value> {
    let payload = payload.unwrap_or(Value::Null);
    if !matches!(tag.as_str(), "AppSetPreventSleep" | "PluginCapture") {
        debug!(tag = %tag, "desktop_rpc");
    }

    match tag.as_str() {
        // ---- App & Sidecar ----
        "AppAwaitInitialization" => {
            let res_dir = app.path().resource_dir().ok();
            let app_data_dir = app.path().app_data_dir().ok();
            let ready = state
                .sidecar
                .ensure_ready(res_dir.as_deref(), app_data_dir.as_deref())
                .await?;
            Ok(serde_json::to_value(ready)?)
        }
        "AppReconnectService" => {
            let res_dir = app.path().resource_dir().ok();
            let app_data_dir = app.path().app_data_dir().ok();
            let ready = state
                .sidecar
                .reconnect(res_dir.as_deref(), app_data_dir.as_deref())
                .await?;
            emit_event(&app, json!({ "_tag": "SidecarChanged", "url": ready.url }));
            Ok(serde_json::to_value(ready)?)
        }
        "AppReadyDeepLinks"
        | "AppAcknowledgeDeepLinks"
        | "AppSetForceFocus"
        | "AppSetNativeTranslations" => Ok(Value::Null),
        "AppIsFirstLaunchOnboardingPending" => {
            Ok(Value::Bool(is_first_launch_pending(&state.storage)))
        }
        "AppFinishFirstLaunchOnboarding" => {
            let mut insert = HashMap::new();
            insert.insert(FIRST_LAUNCH_DONE_KEY.to_owned(), "true".to_owned());
            let _ = state.storage.update(SHELL_PREFS_NAMESPACE, &insert, &[]);
            Ok(Value::Null)
        }
        "AppCheckAppExists" => {
            #[cfg(target_os = "android")]
            {
                Ok(Value::Bool(false))
            }
            #[cfg(not(target_os = "android"))]
            {
                let name = str_field(&payload, "appName")?;
                if cfg!(any(target_os = "windows", target_os = "linux")) {
                    return Ok(Value::Bool(true));
                }
                Ok(Value::Bool(resolve_installed_app_path(&name).is_some()))
            }
        }
        "AppResolveAppPath" => {
            #[cfg(target_os = "android")]
            {
                Ok(Value::Null)
            }
            #[cfg(not(target_os = "android"))]
            {
                let name = str_field(&payload, "appName")?;
                if cfg!(not(target_os = "windows")) {
                    return Ok(Value::String(name));
                }
                let resolved = tokio::task::spawn_blocking(move || resolve_windows_app_path(&name))
                    .await
                    .ok()
                    .flatten();
                Ok(match resolved {
                    Some(path) => Value::String(path.to_string_lossy().into_owned()),
                    None => Value::Null,
                })
            }
        }
        "AppSetBackgroundColor" => {
            #[cfg(not(target_os = "android"))]
            if let Ok(color_hex) = str_field(&payload, "color")
                && let Some(color) = parse_hex_color(&color_hex)
                && let Some(win) = app.get_window("main-window")
            {
                let _ = win.set_background_color(Some(color));
            }
            Ok(Value::Null)
        }
        "AppExportDebugLogs" => {
            let app_data = app.path().app_data_dir().ok();
            let ssh_snap = state.ssh.state_snapshot();
            #[cfg(not(target_os = "android"))]
            let update_json = serde_json::to_string_pretty(&state.updater.snapshot()).ok();
            #[cfg(target_os = "android")]
            let update_json: Option<String> = None;
            let logs = tokio::task::spawn_blocking(move || {
                collect_debug_logs(app_data.as_deref(), &ssh_snap, update_json.as_deref())
            })
            .await
            .unwrap_or_default();
            Ok(Value::String(logs))
        }
        "AppRecordFatalRendererError" => {
            warn!(error = %payload, "renderer reported fatal error");
            Ok(Value::Null)
        }
        "AppGetSpellcheckEnabled" => {
            let val = state.session.spellcheck.lock().map_or(true, |g| *g);
            Ok(Value::Bool(val))
        }
        "AppSetSpellcheckEnabled" => {
            let enabled = payload
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            if let Ok(mut g) = state.session.spellcheck.lock() {
                *g = enabled;
            }
            Ok(Value::Null)
        }
        "AppSetPreventSleep" => {
            let enabled = payload
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let active = state
                .session
                .sleep_blocker
                .lock()
                .is_ok_and(|mut blocker| blocker.set_enabled(enabled));
            Ok(Value::Bool(active))
        }
        "AppGetSelfUpdateState" => {
            #[cfg(not(target_os = "android"))]
            {
                Ok(serde_json::to_value(state.updater.snapshot())?)
            }
            #[cfg(target_os = "android")]
            {
                Ok(json!({
                    "status": "idle",
                    "currentVersion": env!("CARGO_PKG_VERSION"),
                }))
            }
        }
        "AppCheckSelfUpdate" => {
            #[cfg(not(target_os = "android"))]
            {
                let next = state.updater.check(&app).await;
                Ok(serde_json::to_value(next)?)
            }
            #[cfg(target_os = "android")]
            {
                Ok(json!({
                    "status": "up-to-date",
                    "currentVersion": env!("CARGO_PKG_VERSION"),
                }))
            }
        }
        "AppInstallSelfUpdate" => {
            #[cfg(not(target_os = "android"))]
            {
                let next = state.updater.install(&app).await;
                Ok(serde_json::to_value(next)?)
            }
            #[cfg(target_os = "android")]
            {
                Ok(json!({
                    "status": "idle",
                    "currentVersion": env!("CARGO_PKG_VERSION"),
                }))
            }
        }
        "AppRelaunch" => {
            #[cfg(not(target_os = "android"))]
            {
                crate::shutdown_all_async(&app).await;
                app.restart();
            }
            #[cfg(target_os = "android")]
            {
                if let Some(webview) = app.get_webview_window("main") {
                    let _ = webview.eval("window.location.reload()");
                }
                Ok(Value::Null)
            }
        }

        // ---- Storage & Drafts ----
        "StorageItems" => {
            let name = str_field(&payload, "name")?;
            let snap = state.storage.items(&name)?;
            Ok(serde_json::to_value(snap)?)
        }
        "StorageUpdate" => {
            #[derive(Deserialize)]
            struct Req {
                name: String,
                #[serde(default)]
                insert: HashMap<String, String>,
                #[serde(default)]
                remove: Vec<String>,
            }
            let req: Req = serde_json::from_value(payload)?;
            let rev = state.storage.update(&req.name, &req.insert, &req.remove)?;
            Ok(json!(rev))
        }
        "StorageClear" => {
            let name = str_field(&payload, "name")?;
            state.storage.clear(&name)?;
            Ok(Value::Null)
        }
        "DraftsGet" => {
            let key = str_field(&payload, "key")?;
            Ok(match state.storage.draft_get(&key)? {
                Some(v) => Value::String(v),
                None => Value::Null,
            })
        }
        "DraftsSet" => {
            #[derive(Deserialize)]
            struct Req {
                key: String,
                value: String,
                #[serde(default)]
                strict: bool,
            }
            let req: Req = serde_json::from_value(payload)?;
            let missing = state.storage.draft_set(&req.key, &req.value, req.strict)?;
            Ok(serde_json::to_value(missing)?)
        }
        "DraftsDelete" => {
            let key = str_field(&payload, "key")?;
            state.storage.draft_delete(&key)?;
            Ok(Value::Null)
        }
        "DraftsPutBlob" => {
            let bytes = decode_bytes_field(&payload, "data")?;
            let id = state.storage.draft_put_blob(&bytes)?;
            Ok(Value::String(id))
        }
        "DraftsGetBlob" => {
            let id = str_field(&payload, "id")?;
            Ok(match state.storage.draft_get_blob(&id)? {
                Some(bytes) => {
                    Value::String(base64::engine::general_purpose::STANDARD.encode(bytes))
                }
                None => Value::Null,
            })
        }

        // ---- Files, Dialogs & Clipboard ----
        "FilesOpenDirectoryPicker" => {
            #[cfg(not(target_os = "android"))]
            {
                handle_directory_picker(&app, &payload).await
            }
            #[cfg(target_os = "android")]
            {
                Ok(Value::Null)
            }
        }
        "FilesOpenFilePicker" => {
            #[cfg(not(target_os = "android"))]
            {
                handle_file_picker(&app, &state, &payload).await
            }
            #[cfg(target_os = "android")]
            {
                Ok(Value::Null)
            }
        }
        "FilesReadPickedFile" => {
            let token = str_field(&payload, "token")?;
            let path_str = str_field(&payload, "path")?;
            let allowed = {
                let guard = state
                    .session
                    .picked_files
                    .lock()
                    .map_err(|_| DesktopError::Sidecar("picked files mutex poisoned".into()))?;
                guard
                    .get(&token)
                    .is_some_and(|list| list.iter().any(|p| p.to_string_lossy() == path_str))
            };
            if !allowed {
                return Err(DesktopError::InvalidArgument(
                    "file path not authorized by picker token".into(),
                ));
            }
            let bytes = tokio::fs::read(&path_str).await?;
            Ok(Value::String(
                base64::engine::general_purpose::STANDARD.encode(bytes),
            ))
        }
        "FilesReleasePickedFiles" => {
            let token = str_field(&payload, "token")?;
            if let Ok(mut guard) = state.session.picked_files.lock() {
                guard.remove(&token);
            }
            Ok(Value::Null)
        }
        "FilesSaveFile" => {
            #[cfg(not(target_os = "android"))]
            {
                handle_save_file(&app, &payload).await
            }
            #[cfg(target_os = "android")]
            {
                Ok(Value::Bool(false))
            }
        }
        "FilesOpenExternal" => {
            let url = str_field(&payload, "url")?;
            let _ = app.opener().open_url(url, None::<&str>);
            Ok(Value::Null)
        }
        "FilesOpenBrowser" => {
            let url = str_field(&payload, "url")?;
            let ok = app.opener().open_url(url, None::<&str>).is_ok();
            Ok(Value::Bool(ok))
        }
        "FilesOpenLocalFile" => {
            #[cfg(not(target_os = "android"))]
            {
                let target = str_field(&payload, "url")?;
                let decoded = decode_local_file_target(&target);
                let _ = app.opener().open_path(decoded, None::<&str>);
            }
            Ok(Value::Null)
        }
        "FilesOpenPath" => {
            #[cfg(not(target_os = "android"))]
            {
                let path = str_field(&payload, "path")?;
                let application = payload
                    .get("application")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                handle_open_path(&app, &path, application.as_deref()).await
            }
            #[cfg(target_os = "android")]
            {
                Ok(Value::Null)
            }
        }
        "FilesRevealPath" => {
            #[cfg(not(target_os = "android"))]
            {
                let path = str_field(&payload, "path")?;
                if !Path::new(&path).exists() {
                    return Ok(Value::Bool(false));
                }
                let ok = app.opener().reveal_item_in_dir(path).is_ok();
                Ok(Value::Bool(ok))
            }
            #[cfg(target_os = "android")]
            {
                Ok(Value::Bool(false))
            }
        }
        "FilesReadClipboardImage" => {
            #[cfg(not(target_os = "android"))]
            {
                handle_read_clipboard_image().await
            }
            #[cfg(target_os = "android")]
            {
                Ok(Value::Null)
            }
        }
        "FilesWriteClipboardText" => {
            #[cfg(not(target_os = "android"))]
            {
                let text = str_field(&payload, "text")?;
                let _ = tokio::task::spawn_blocking(move || {
                    if let Ok(mut clipboard) = arboard::Clipboard::new() {
                        let _ = clipboard.set_text(text);
                    }
                })
                .await;
            }
            Ok(Value::Null)
        }

        // ---- Window & Menu ----
        "WindowThemeReady" | "WindowShow" => {
            #[cfg(not(target_os = "android"))]
            if let Some(win) = app.get_window("main-window") {
                if win.is_minimized().unwrap_or(false) {
                    let _ = win.unminimize();
                }
                let _ = win.show();
            }
            Ok(Value::Null)
        }
        "WindowSetFocus" => {
            #[cfg(not(target_os = "android"))]
            if let Some(win) = app.get_window("main-window") {
                if win.is_minimized().unwrap_or(false) {
                    let _ = win.unminimize();
                }
                let _ = win.set_focus();
            }
            Ok(Value::Null)
        }
        "WindowGetFocused" => {
            #[cfg(not(target_os = "android"))]
            let focused = app
                .get_window("main-window")
                .and_then(|w| w.is_focused().ok())
                .unwrap_or(true);
            #[cfg(target_os = "android")]
            let focused = true;
            Ok(Value::Bool(focused))
        }
        "WindowGetFullscreen" => {
            #[cfg(not(target_os = "android"))]
            let full = app
                .get_window("main-window")
                .and_then(|w| w.is_fullscreen().ok())
                .unwrap_or(false);
            #[cfg(target_os = "android")]
            let full = false;
            Ok(Value::Bool(full))
        }
        "WindowRequestMicrophone" => {
            #[cfg(not(target_os = "android"))]
            {
                let audio = Arc::clone(&state.audio);
                let available = tokio::task::spawn_blocking(move || audio.has_input_device())
                    .await
                    .unwrap_or(false);
                Ok(Value::Bool(available))
            }
            #[cfg(target_os = "android")]
            {
                Ok(Value::Bool(false))
            }
        }
        "WindowSetVoiceCallActive" | "WindowSetTrafficLightsPosition" => Ok(Value::Null),
        "MenuRunAction" => {
            let action = str_field(&payload, "action")?;
            handle_menu_action(&app, &state, &action);
            Ok(Value::Null)
        }
        "WindowGetZoomFactor" => {
            let factor = state.session.zoom_factor.lock().map_or(1.0, |g| *g);
            Ok(json!(factor))
        }
        "WindowSetZoomFactor" => {
            let factor = payload
                .get("factor")
                .and_then(Value::as_f64)
                .unwrap_or(1.0)
                .clamp(0.2, 10.0);
            if let Ok(mut g) = state.session.zoom_factor.lock() {
                *g = factor;
            }
            #[cfg(not(target_os = "android"))]
            if let Some(webview) = app.get_webview("main") {
                let _ = webview.set_zoom(factor);
            }
            Ok(Value::Null)
        }
        "WindowGetZoomLevel" => {
            let level = state.session.zoom_level.lock().map_or(1.0, |g| *g);
            Ok(json!(level))
        }
        "WindowSetZoomLevel" => {
            let level = payload
                .get("level")
                .and_then(Value::as_f64)
                .unwrap_or(1.0)
                .clamp(0.2, 10.0);
            apply_zoom_level(&app, &state, level);
            Ok(Value::Null)
        }
        "WindowGetPinchZoomEnabled" => {
            let val = state.session.pinch_zoom.lock().is_ok_and(|g| *g);
            Ok(Value::Bool(val))
        }
        "WindowSetPinchZoomEnabled" => {
            let enabled = payload
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Ok(mut g) = state.session.pinch_zoom.lock() {
                *g = enabled;
            }
            emit_event(
                &app,
                json!({ "_tag": "WindowPinchZoomChanged", "enabled": enabled }),
            );
            Ok(Value::Null)
        }
        "WindowSetTitlebar" => {
            #[cfg(not(target_os = "android"))]
            if let Some(mode) = payload
                .get("theme")
                .and_then(|t| t.get("mode"))
                .and_then(Value::as_str)
                && let Some(win) = app.get_window("main-window")
            {
                let theme = match mode {
                    "light" => Some(tauri::Theme::Light),
                    "dark" => Some(tauri::Theme::Dark),
                    _ => None,
                };
                let _ = win.set_theme(theme);
            }
            Ok(Value::Null)
        }

        // ---- GUI Plugin Host Bridge ----
        "PluginCall" => {
            let ipc = str_field(&payload, "ipc")?;
            let method = str_field(&payload, "method")?;
            let input = payload.get("input").cloned().unwrap_or(Value::Null);
            match ipc.as_str() {
                "ssh" => state.ssh.handle_call(&app, &method, input).await,
                #[cfg(not(target_os = "android"))]
                "wsl" => state.wsl.handle_call(&app, &method, input).await,
                #[cfg(not(target_os = "android"))]
                "desktop.capture" => state.capture.handle_call(&method, input).await,
                #[cfg(not(target_os = "android"))]
                "desktop.overlay" => state.overlay.handle_call(&app, &method, input).await,
                #[cfg(not(target_os = "android"))]
                "desktop.media" => {
                    state
                        .media
                        .handle_call(&app, &state.embeds, &state.audio, &method, input)
                        .await
                }
                #[cfg(not(target_os = "android"))]
                "desktop.auth" => handle_desktop_auth_call(&app, &state, &method, &input).await,
                #[cfg(not(target_os = "android"))]
                "desktop.recording" => state.recording.handle_call(&app, &method, input),
                #[cfg(not(target_os = "android"))]
                "desktop.badge" => state.badge.handle_call(&app, &method, &input),
                "desktop.secrets" => state.secrets.handle_call(&method, input).await,
                #[cfg(not(target_os = "android"))]
                "desktop.netProxy" => state.net_proxy.handle_call(&app, &method, input).await,
                #[cfg(not(target_os = "android"))]
                "desktop.video" => state.video.handle_call(&app, &method, input).await,
                "desktop.plugins" => {
                    crate::plugins::handle_desktop_plugins_call(&app, &state, &method, input).await
                }
                other => Err(DesktopError::Plugin {
                    code: "unavailable".into(),
                    message: format!("main plugin IPC `{other}` is unavailable on this platform"),
                }),
            }
        }
        "PluginSubscribe" => {
            let ipc = str_field(&payload, "ipc")?;
            match ipc.as_str() {
                "ssh" => Ok(json!({
                    "available": true,
                    "state": state.ssh.state_snapshot(),
                })),
                #[cfg(not(target_os = "android"))]
                "wsl" => Ok(json!({
                    "available": true,
                    "state": state.wsl.state_snapshot(),
                })),
                #[cfg(not(target_os = "android"))]
                "desktop.capture" | "desktop.overlay" | "desktop.media" | "desktop.auth"
                | "desktop.recording" | "desktop.badge" | "desktop.netProxy" | "desktop.video" => {
                    Ok(json!({ "available": true }))
                }
                "desktop.secrets" | "desktop.plugins" => Ok(json!({ "available": true })),
                _ => Ok(json!({ "available": false })),
            }
        }
        "PluginEmbed" => {
            #[cfg(not(target_os = "android"))]
            {
                #[derive(Deserialize)]
                struct Req {
                    id: String,
                    layout: Option<EmbedLayout>,
                }
                let req: Req = serde_json::from_value(payload)?;
                state.embeds.set_layout(&app, &req.id, req.layout)?;
            }
            Ok(Value::Null)
        }
        "PluginCapture" => Ok(Value::Null),
        "PluginMenubarItem" | "PluginConfigure" => Ok(Value::Null),
        "PluginMenubarItems" => Ok(json!([])),
        "PluginGuis" => {
            let guis = crate::plugins::build_plugin_guis();
            Ok(serde_json::to_value(guis)?)
        }
        "PluginList" => Ok(Value::Array(crate::plugins::build_plugin_list(
            &state.storage,
        )?)),
        "PluginEnable" => {
            let id = str_field(&payload, "id")?;
            state.storage.set_plugin_enabled(&id, true)?;
            emit_plugin_updates(&app, &state);
            Ok(Value::Null)
        }
        "PluginDisable" => {
            let id = str_field(&payload, "id")?;
            state.storage.set_plugin_enabled(&id, false)?;
            emit_plugin_updates(&app, &state);
            Ok(Value::Null)
        }
        "PluginReload" => {
            emit_plugin_updates(&app, &state);
            Ok(Value::Null)
        }

        other => Err(DesktopError::UnsupportedRpc(other.to_owned())),
    }
}

fn emit_event(app: &AppHandle, event: Value) {
    if let Err(err) = app.emit_to("main", "desktop-event", event) {
        warn!("failed emitting desktop event: {err}");
    }
}

#[cfg(not(target_os = "android"))]
async fn handle_desktop_auth_call(
    app: &AppHandle,
    state: &AppState,
    method: &str,
    input: &Value,
) -> DesktopResult<Value> {
    match method {
        "startLoopback" => {
            let timeout_ms = input
                .get("timeoutMs")
                .and_then(Value::as_u64)
                .unwrap_or(180_000)
                .clamp(15_000, 600_000);
            let (oauth_state, code_verifier, code_challenge) =
                crate::native_hub::generate_oauth_pkce_params();
            let (redirect_uri, rx) = state
                .native_hub
                .register_oauth_callback(&oauth_state)
                .await?;

            let flow_id = oauth_state.clone();
            let app_handle = app.clone();
            let hub = std::sync::Arc::clone(&state.native_hub);
            tokio::spawn(async move {
                let wait =
                    tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), rx).await;
                match wait {
                    Ok(Ok(cb)) => {
                        if let Some(win) = app_handle.get_window("main-window") {
                            let _ = win.set_focus();
                        } else if let Some(win) = app_handle.get_webview_window("main") {
                            let _ = win.set_focus();
                        }
                        emit_event(
                            &app_handle,
                            json!({
                                "_tag": "PluginEvent",
                                "ipc": "desktop.auth",
                                "name": "callback",
                                "data": {
                                    "id": flow_id,
                                    "state": cb.state,
                                    "code": cb.code,
                                    "error": cb.error,
                                    "errorDescription": cb.error_description,
                                    "timedOut": false,
                                },
                            }),
                        );
                    }
                    Ok(Err(_)) => {
                        // Canceled explicitly before callback arrived.
                    }
                    Err(_) => {
                        hub.unregister_oauth_callback(&flow_id);
                        emit_event(
                            &app_handle,
                            json!({
                                "_tag": "PluginEvent",
                                "ipc": "desktop.auth",
                                "name": "callback",
                                "data": {
                                    "id": flow_id,
                                    "state": flow_id,
                                    "code": Value::Null,
                                    "error": "timeout",
                                    "errorDescription": "OAuth callback timed out",
                                    "timedOut": true,
                                },
                            }),
                        );
                    }
                }
            });

            Ok(json!({
                "flowId": oauth_state,
                "redirectUri": redirect_uri,
                "state": oauth_state,
                "codeVerifier": code_verifier,
                "codeChallenge": code_challenge,
                "codeChallengeMethod": "S256",
            }))
        }
        "cancelLoopback" => {
            let flow_id = str_field(input, "flowId")?;
            state.native_hub.unregister_oauth_callback(&flow_id);
            Ok(Value::Null)
        }
        other => Err(DesktopError::Plugin {
            code: "unknown_method".into(),
            message: format!("unknown desktop.auth method `{other}`"),
        }),
    }
}

fn str_field(payload: &Value, key: &str) -> DesktopResult<String> {
    payload
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| DesktopError::InvalidArgument(format!("missing string field `{key}`")))
}

fn decode_bytes_field(payload: &Value, key: &str) -> DesktopResult<Vec<u8>> {
    let field = payload
        .get(key)
        .ok_or_else(|| DesktopError::InvalidArgument(format!("missing binary field `{key}`")))?;
    if let Some(b64) = field.as_str() {
        return base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|err| {
                DesktopError::InvalidArgument(format!("invalid base64 `{key}`: {err}"))
            });
    }
    if let Some(arr) = field.as_array() {
        let mut out = Vec::with_capacity(arr.len());
        for v in arr {
            let num = v
                .as_u64()
                .and_then(|n| u8::try_from(n).ok())
                .ok_or_else(|| DesktopError::InvalidArgument(format!("invalid byte in `{key}`")))?;
            out.push(num);
        }
        return Ok(out);
    }
    Err(DesktopError::InvalidArgument(format!(
        "expected base64 string or byte array for `{key}`"
    )))
}

#[cfg(not(target_os = "android"))]
async fn handle_directory_picker(app: &AppHandle, payload: &Value) -> DesktopResult<Value> {
    let options = payload.get("options");
    let multiple = options
        .and_then(|o| o.get("multiple"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let title = options
        .and_then(|o| o.get("title"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let default_path = options
        .and_then(|o| o.get("defaultPath"))
        .and_then(Value::as_str)
        .map(PathBuf::from);

    let mut dialog = app.dialog().file();
    if let Some(t) = title {
        dialog = dialog.set_title(t);
    }
    if let Some(dir) = default_path
        && dir.is_dir()
    {
        dialog = dialog.set_directory(dir);
    }

    if multiple {
        let (tx, rx) = tokio::sync::oneshot::channel();
        dialog.pick_folders(move |picked| {
            let _ = tx.send(picked);
        });
        let picked = rx.await.ok().flatten();
        Ok(match picked {
            Some(paths) => {
                let strings: Vec<String> = paths
                    .into_iter()
                    .filter_map(|fp| fp.into_path().ok())
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                if strings.is_empty() {
                    Value::Null
                } else {
                    serde_json::to_value(strings)?
                }
            }
            None => Value::Null,
        })
    } else {
        let (tx, rx) = tokio::sync::oneshot::channel();
        dialog.pick_folder(move |picked| {
            let _ = tx.send(picked);
        });
        let picked = rx.await.ok().flatten();
        Ok(match picked.and_then(|fp| fp.into_path().ok()) {
            Some(path) => Value::String(path.to_string_lossy().into_owned()),
            None => Value::Null,
        })
    }
}

#[cfg(not(target_os = "android"))]
async fn handle_file_picker(
    app: &AppHandle,
    state: &AppState,
    payload: &Value,
) -> DesktopResult<Value> {
    let options = payload.get("options");
    let multiple = options
        .and_then(|o| o.get("multiple"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let title = options
        .and_then(|o| o.get("title"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let default_path = options
        .and_then(|o| o.get("defaultPath"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let extensions = options
        .and_then(|o| o.get("extensions"))
        .and_then(Value::as_array)
        .map(|arr| normalize_picker_extensions(arr.iter().filter_map(Value::as_str)))
        .unwrap_or_default();

    let mut dialog = app.dialog().file();
    if let Some(t) = title {
        dialog = dialog.set_title(t);
    }
    if let Some(dp) = default_path {
        if dp.is_dir() {
            dialog = dialog.set_directory(dp);
        } else {
            if let Some(parent) = dp.parent().filter(|p| p.is_dir()) {
                dialog = dialog.set_directory(parent);
            }
            if let Some(file_name) = dp.file_name().and_then(|n| n.to_str()) {
                dialog = dialog.set_file_name(file_name);
            }
        }
    }
    if !extensions.is_empty() {
        let ext_refs: Vec<&str> = extensions.iter().map(String::as_str).collect();
        dialog = dialog.add_filter("Files", &ext_refs);
    }

    let paths: Vec<PathBuf> = if multiple {
        let (tx, rx) = tokio::sync::oneshot::channel();
        dialog.pick_files(move |picked| {
            let _ = tx.send(picked);
        });
        rx.await
            .ok()
            .flatten()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|fp| fp.into_path().ok())
            .collect()
    } else {
        let (tx, rx) = tokio::sync::oneshot::channel();
        dialog.pick_file(move |picked| {
            let _ = tx.send(picked);
        });
        rx.await
            .ok()
            .flatten()
            .and_then(|fp| fp.into_path().ok())
            .into_iter()
            .collect()
    };

    if paths.is_empty() {
        return Ok(Value::Null);
    }

    let (token, files_meta) = state.session.authorize_picked_files(paths)?;
    Ok(json!({ "token": token, "files": files_meta }))
}

#[cfg(not(target_os = "android"))]
fn normalize_picker_extensions<'a>(raw: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw {
        let trimmed = item
            .trim()
            .trim_start_matches('*')
            .trim_start_matches('.')
            .to_ascii_lowercase();
        if trimmed.is_empty() || trimmed == "*" || out.iter().any(|existing| existing == &trimmed) {
            continue;
        }
        out.push(trimmed);
    }
    out
}

#[cfg(any(target_os = "macos", test))]
fn escape_applescript_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push(' '),
            '\r' => {}
            other => out.push(other),
        }
    }
    out
}

#[cfg(not(target_os = "android"))]
async fn handle_save_file(app: &AppHandle, payload: &Value) -> DesktopResult<Value> {
    let content = str_field(payload, "content")?;
    let options = payload.get("options");
    let title = options
        .and_then(|o| o.get("title"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let default_path = options
        .and_then(|o| o.get("defaultPath"))
        .and_then(Value::as_str)
        .map(str::to_owned);

    let mut dialog = app.dialog().file();
    if let Some(t) = title {
        dialog = dialog.set_title(t);
    }
    if let Some(dp) = default_path {
        let dp_path = PathBuf::from(&dp);
        if let Some(parent) = dp_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty() && p.is_dir())
        {
            dialog = dialog.set_directory(parent);
        }
        if let Some(file_name) = dp_path.file_name().and_then(|n| n.to_str()) {
            dialog = dialog.set_file_name(file_name);
        } else {
            dialog = dialog.set_file_name(dp);
        }
    }

    let (tx, rx) = tokio::sync::oneshot::channel();
    dialog.save_file(move |picked| {
        let _ = tx.send(picked);
    });
    let Some(target) = rx.await.ok().flatten().and_then(|fp| fp.into_path().ok()) else {
        return Ok(Value::Bool(false));
    };
    tokio::fs::write(target, content).await?;
    Ok(Value::Bool(true))
}

#[cfg(not(target_os = "android"))]
fn resolve_installed_app_path(app_name: &str) -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        let bundle = if Path::new(app_name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
        {
            app_name.to_owned()
        } else {
            format!("{app_name}.app")
        };
        let mut mac_candidates = vec![
            Path::new("/Applications").join(&bundle),
            Path::new("/System/Applications").join(&bundle),
            Path::new("/System/Applications/Utilities").join(&bundle),
        ];
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            mac_candidates.push(home.join("Applications").join(&bundle));
        }
        for candidate in mac_candidates {
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }

    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(app_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(not(target_os = "android"))]
fn decode_local_file_target(target: &str) -> String {
    if target.starts_with("file://")
        && let Ok(parsed) = url::Url::parse(target)
        && let Ok(path) = parsed.to_file_path()
    {
        return path.to_string_lossy().into_owned();
    }
    target.strip_prefix("file://").unwrap_or(target).to_owned()
}

#[cfg(not(target_os = "android"))]
fn resolve_windows_app_path(app_name: &str) -> Option<PathBuf> {
    let mut cmd = Command::new("where");
    cmd.arg(app_name)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }

    let output = cmd.output().ok()?;
    if !output.status.success() {
        return resolve_installed_app_path(app_name);
    }

    let paths: Vec<PathBuf> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect();

    if let Some(exe) = paths.iter().find(|p| has_ext(p, "exe")) {
        return Some(exe.clone());
    }

    for file in &paths {
        if (has_ext(file, "cmd") || has_ext(file, "bat"))
            && let Ok(content) = std::fs::read_to_string(file)
            && let Some(resolved) = resolve_exe_from_cmd_wrapper(file, &content)
        {
            return Some(resolved);
        }
        if file.extension().is_none() {
            for ext in ["cmd", "bat"] {
                let candidate = PathBuf::from(format!("{}.{ext}", file.display()));
                if let Ok(content) = std::fs::read_to_string(&candidate)
                    && let Some(resolved) = resolve_exe_from_cmd_wrapper(&candidate, &content)
                {
                    return Some(resolved);
                }
            }
        }
    }

    paths.into_iter().next()
}

#[cfg(not(target_os = "android"))]
fn has_ext(path: &Path, expected: &str) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case(expected))
}

#[cfg(not(target_os = "android"))]
fn resolve_exe_from_cmd_wrapper(wrapper_file: &Path, content: &str) -> Option<PathBuf> {
    let base = wrapper_file.parent()?;
    for token in content.split('"').map(str::trim) {
        let lower = token.to_ascii_lowercase();
        if !lower.contains(".exe") {
            continue;
        }
        if let Some(idx) = lower.find("%~dp0") {
            let suffix = &token[idx + 5..];
            let mut resolved = base.to_path_buf();
            for part in suffix.replace('/', "\\").split('\\') {
                if part.is_empty() || part == "." {
                    continue;
                }
                if part == ".." {
                    if let Some(parent) = resolved.parent() {
                        resolved = parent.to_path_buf();
                    }
                } else {
                    resolved = resolved.join(part);
                }
            }
            if resolved.is_file() {
                return Some(resolved);
            }
        }
        let direct = PathBuf::from(token);
        if direct.is_file() {
            return Some(direct);
        }
    }
    None
}

#[cfg(not(target_os = "android"))]
async fn handle_open_path(
    app: &AppHandle,
    target: &str,
    application: Option<&str>,
) -> DesktopResult<Value> {
    let Some(application) = application.filter(|a| !a.is_empty()) else {
        return match app.opener().open_path(target, None::<&str>) {
            Ok(()) => Ok(Value::Null),
            Err(err) => Ok(Value::String(err.to_string())),
        };
    };

    if cfg!(target_os = "macos") {
        let out = tokio::process::Command::new("open")
            .args(["-a", application, target])
            .output()
            .await;
        return match out {
            Ok(o) if o.status.success() => Ok(Value::Null),
            Ok(o) => {
                let err = String::from_utf8_lossy(&o.stderr).trim().to_owned();
                Ok(Value::String(if err.is_empty() {
                    format!("open -a {application} failed")
                } else {
                    err
                }))
            }
            Err(err) => Ok(Value::String(err.to_string())),
        };
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let base_name = Path::new(application)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(application)
            .to_ascii_lowercase();
        let target_path = Path::new(target);
        let cwd = if target_path.is_dir() {
            target_path.to_path_buf()
        } else {
            target_path
                .parent()
                .map_or_else(|| target_path.to_path_buf(), Path::to_path_buf)
        };

        if matches!(
            base_name.as_str(),
            "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe"
        ) {
            let status = tokio::process::Command::new("cmd.exe")
                .args(["/d", "/c", "start", "", application, "-NoExit"])
                .current_dir(&cwd)
                .creation_flags(0x0800_0000)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
            return match status {
                Ok(s) if s.success() => Ok(Value::Null),
                Ok(s) => Ok(Value::String(format!("start exited with status {s}"))),
                Err(err) => Ok(Value::String(err.to_string())),
            };
        }

        if matches!(base_name.as_str(), "wt" | "wt.exe") {
            let spawn_res = tokio::process::Command::new(application)
                .args(["-d", &cwd.to_string_lossy()])
                .creation_flags(0x0800_0000)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            return match spawn_res {
                Ok(_) => Ok(Value::Null),
                Err(err) => Ok(Value::String(err.to_string())),
            };
        }

        if has_ext(Path::new(application), "cmd") || has_ext(Path::new(application), "bat") {
            let spawn_res = tokio::process::Command::new("cmd.exe")
                .args(["/d", "/s", "/c", application, target])
                .creation_flags(0x0800_0000)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            return match spawn_res {
                Ok(_) => Ok(Value::Null),
                Err(err) => Ok(Value::String(err.to_string())),
            };
        }
    }

    match app.opener().open_path(target, Some(application)) {
        Ok(()) => Ok(Value::Null),
        Err(err) => Ok(Value::String(err.to_string())),
    }
}

#[cfg(not(target_os = "android"))]
async fn handle_read_clipboard_image() -> DesktopResult<Value> {
    let encoded = tokio::task::spawn_blocking(|| -> Option<Value> {
        let mut clipboard = arboard::Clipboard::new().ok()?;
        let image = clipboard.get_image().ok()?;
        let width = u32::try_from(image.width).ok()?;
        let height = u32::try_from(image.height).ok()?;
        if width == 0 || height == 0 {
            return None;
        }
        let mut png_bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png_bytes, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().ok()?;
            writer.write_image_data(&image.bytes).ok()?;
        }
        let b64 = base64::engine::general_purpose::STANDARD.encode(png_bytes);
        Some(json!({
            "buffer": b64,
            "width": width,
            "height": height,
        }))
    })
    .await
    .ok()
    .flatten();

    Ok(encoded.unwrap_or(Value::Null))
}

fn emit_plugin_updates(app: &AppHandle, state: &AppState) {
    state.plugins.record_current();
    crate::plugins::emit_all_plugin_updates(app, &state.storage);
}

fn snap_zoom_level(raw: f64) -> f64 {
    let clamped = raw.clamp(0.5, 2.0);
    DESKTOP_ZOOM_LEVELS
        .iter()
        .copied()
        .min_by(|a, b| (a - clamped).abs().total_cmp(&(b - clamped).abs()))
        .unwrap_or(1.0)
}

fn apply_zoom_level(app: &AppHandle, state: &AppState, level: f64) {
    let snapped = snap_zoom_level(level);
    if let Ok(mut g) = state.session.zoom_level.lock() {
        *g = snapped;
    }
    if let Ok(mut g) = state.session.zoom_factor.lock() {
        *g = snapped;
    }
    let mut insert = HashMap::new();
    insert.insert(ZOOM_LEVEL_KEY.to_owned(), snapped.to_string());
    if let Err(err) = state.storage.update(SHELL_PREFS_NAMESPACE, &insert, &[]) {
        debug!("failed to persist zoom level: {err}");
    }
    #[cfg(not(target_os = "android"))]
    if let Some(webview) = app.get_webview("main") {
        let _ = webview.set_zoom(snapped);
    }
    emit_event(
        app,
        json!({ "_tag": "WindowZoomChanged", "factor": snapped, "level": snapped }),
    );
}

pub(crate) fn handle_menu_action(app: &AppHandle, state: &AppState, action: &str) {
    match action {
        "app.relaunch" => {
            #[cfg(not(target_os = "android"))]
            {
                let app_clone = app.clone();
                tauri::async_runtime::spawn(async move {
                    crate::shutdown_all_async(&app_clone).await;
                    app_clone.restart();
                });
            }
            #[cfg(target_os = "android")]
            if let Some(webview) = app.get_webview_window("main") {
                let _ = webview.eval("window.location.reload()");
            }
        }
        "app.installCli" => {
            #[cfg(not(target_os = "android"))]
            {
                let res_dir = app.path().resource_dir().ok();
                tokio::spawn(async move {
                    match install_cli_binary(res_dir.as_deref()) {
                        Ok(dest) => info!(path = %dest.display(), "installed Pigu CLI binary"),
                        Err(err) => warn!(error = %err, "failed installing Pigu CLI binary"),
                    }
                });
            }
        }
        "view.reload" => {
            crate::reset_main_window_surfaces(app);
            #[cfg(not(target_os = "android"))]
            if let Some(webview) = app.get_webview("main") {
                let _ = webview.eval("window.location.reload()");
            }
            #[cfg(target_os = "android")]
            if let Some(webview) = app.get_webview_window("main") {
                let _ = webview.eval("window.location.reload()");
            }
        }
        "view.toggleDevTools" =>
        {
            #[cfg(all(debug_assertions, not(target_os = "android")))]
            if let Some(webview) = app.get_webview("main") {
                if webview.is_devtools_open() {
                    webview.close_devtools();
                } else {
                    webview.open_devtools();
                }
            }
        }
        "edit.undo" | "edit.redo" | "edit.cut" | "edit.copy" | "edit.paste" | "edit.selectAll" => {
            let cmd = match action {
                "edit.undo" => "undo",
                "edit.redo" => "redo",
                "edit.cut" => "cut",
                "edit.copy" => "copy",
                "edit.paste" => "paste",
                _ => "selectAll",
            };
            #[cfg(not(target_os = "android"))]
            if let Some(webview) = app.get_webview("main") {
                let _ = webview.eval(format!("document.execCommand('{cmd}')"));
            }
            #[cfg(target_os = "android")]
            if let Some(webview) = app.get_webview_window("main") {
                let _ = webview.eval(format!("document.execCommand('{cmd}')"));
            }
        }
        "view.resetZoom" => apply_zoom_level(app, state, 1.0),
        "view.zoomIn" => {
            let cur = state.session.zoom_level.lock().map_or(1.0, |g| *g);
            let next = DESKTOP_ZOOM_LEVELS
                .iter()
                .copied()
                .find(|&lvl| lvl > cur + 0.001)
                .unwrap_or(2.0);
            apply_zoom_level(app, state, next);
        }
        "view.zoomOut" => {
            let cur = state.session.zoom_level.lock().map_or(1.0, |g| *g);
            let next = DESKTOP_ZOOM_LEVELS
                .iter()
                .rev()
                .copied()
                .find(|&lvl| lvl < cur - 0.001)
                .unwrap_or(0.5);
            apply_zoom_level(app, state, next);
        }
        "view.toggleFullscreen" => {
            #[cfg(not(target_os = "android"))]
            if let Some(win) = app.get_window("main-window")
                && let Ok(full) = win.is_fullscreen()
            {
                let _ = win.set_fullscreen(!full);
            }
        }
        "window.close" =>
        {
            #[cfg(not(target_os = "android"))]
            if let Some(win) = app.get_window("main-window") {
                let _ = win.close();
            }
        }
        "window.minimize" =>
        {
            #[cfg(not(target_os = "android"))]
            if let Some(win) = app.get_window("main-window") {
                let _ = win.minimize();
            }
        }
        "window.toggleMaximize" => {
            #[cfg(not(target_os = "android"))]
            if let Some(win) = app.get_window("main-window")
                && let Ok(max) = win.is_maximized()
            {
                if max {
                    let _ = win.unmaximize();
                } else {
                    let _ = win.maximize();
                }
            }
        }
        _ => {}
    }
}

fn collect_debug_logs(
    app_data_dir: Option<&Path>,
    ssh_state: &crate::ssh::SshStatePayload,
    update_state_json: Option<&str>,
) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(out, "=== Pigu Desktop Diagnostics ===");
    let _ = writeln!(out, "Version: {}", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(
        out,
        "OS: {} / {}",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let _ = writeln!(out, "Packaged: {}", !cfg!(debug_assertions));
    if let Some(upd) = update_state_json {
        let _ = writeln!(out, "\n--- Updater State ---\n{upd}");
    }
    if let Ok(ssh) = serde_json::to_string_pretty(ssh_state) {
        let _ = writeln!(out, "\n--- SSH State ---\n{ssh}");
    }
    let mut log_dirs = Vec::new();
    if let Some(dir) = app_data_dir {
        log_dirs.push(dir.join("logs"));
        log_dirs.push(dir.to_path_buf());
    }
    if let Some(home) = crate::resolve_user_home_dir() {
        log_dirs.push(home.join(".local").join("share").join("pigu").join("logs"));
        log_dirs.push(home.join(".pigu").join("logs"));
    }
    for dir in log_dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| matches!(e, "log" | "txt"))
            })
            .collect();
        files.sort();
        for file in files.into_iter().rev().take(3) {
            if let Ok(raw) = std::fs::read_to_string(&file) {
                let tail_start = raw.len().saturating_sub(32_768);
                let mut start = tail_start;
                while start < raw.len() && !raw.is_char_boundary(start) {
                    start += 1;
                }
                let _ = writeln!(out, "\n--- Log: {} ---\n{}", file.display(), &raw[start..]);
            }
            if out.len() > 220_000 {
                break;
            }
        }
    }
    out
}

#[cfg(not(target_os = "android"))]
fn install_cli_binary(resource_dir: Option<&Path>) -> Result<PathBuf, String> {
    let bin_name = if cfg!(windows) { "pigu.exe" } else { "pigu" };
    let mut candidates = Vec::new();
    if let Some(res) = resource_dir {
        candidates.push(res.join(bin_name));
        candidates.push(res.join("bin").join(bin_name));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        candidates.push(parent.join(bin_name));
    }
    let src = candidates
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| format!("bundled `{bin_name}` sidecar not found"))?;
    let home = crate::resolve_user_home_dir()
        .ok_or_else(|| "cannot resolve user home directory".to_owned())?;
    let dest_dir = home.join(".pigu").join("bin");
    std::fs::create_dir_all(&dest_dir).map_err(|e| e.to_string())?;
    let dest = dest_dir.join(bin_name);
    if dest != src {
        std::fs::copy(&src, &dest).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755));
        }
    }
    Ok(dest)
}

#[cfg(not(target_os = "android"))]
fn parse_hex_color(hex: &str) -> Option<tauri::window::Color> {
    let clean = hex.trim().trim_start_matches('#');
    if clean.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&clean[0..2], 16).ok()?;
    let g = u8::from_str_radix(&clean[2..4], 16).ok()?;
    let b = u8::from_str_radix(&clean[4..6], 16).ok()?;
    Some(tauri::window::Color(r, g, b, 255))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn snaps_zoom_to_supported_desktop_levels() {
        assert!((snap_zoom_level(1.0) - 1.0).abs() < f64::EPSILON);
        assert!((snap_zoom_level(1.12) - 1.1).abs() < f64::EPSILON);
        assert!((snap_zoom_level(0.2) - 0.5).abs() < f64::EPSILON);
        assert!((snap_zoom_level(5.0) - 2.0).abs() < f64::EPSILON);
    }

    #[test]
    fn restores_persisted_zoom_level_from_storage() {
        let dir = std::env::temp_dir().join(format!("pigu-rpc-test-{}", Uuid::new_v4()));
        let storage = DesktopStorage::open(&dir.join("test.db")).unwrap();

        let default_state = ShellSessionState::load(&storage);
        assert!((default_state.initial_zoom() - 1.0).abs() < f64::EPSILON);

        let mut insert = HashMap::new();
        insert.insert(ZOOM_LEVEL_KEY.to_owned(), "1.25".to_owned());
        storage.update(SHELL_PREFS_NAMESPACE, &insert, &[]).unwrap();

        let loaded = ShellSessionState::load(&storage);
        assert!((loaded.initial_zoom() - 1.25).abs() < f64::EPSILON);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn normalizes_file_picker_extensions() {
        let normalized =
            normalize_picker_extensions([".PNG", " jpg ", "*.md", "png", "", "*", " .rs "]);
        assert_eq!(normalized, vec!["png", "jpg", "md", "rs"]);
    }

    #[test]
    fn escapes_applescript_notification_strings() {
        assert_eq!(
            escape_applescript_string("Task \"build\" \\ done\r\nnow"),
            "Task \\\"build\\\" \\\\ done now"
        );
    }

    #[test]
    fn authorizes_picked_files_with_metadata() {
        let dir = std::env::temp_dir().join(format!("pigu-rpc-pick-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.txt");
        std::fs::write(&file, b"hello").unwrap();

        let storage = DesktopStorage::open(&dir.join("test.db")).unwrap();
        let session = ShellSessionState::load(&storage);
        let (token, meta) = session.authorize_picked_files(vec![file.clone()]).unwrap();

        assert_ne!(token, "");
        assert_eq!(meta.len(), 1);
        assert_eq!(meta[0]["name"], "sample.txt");
        assert_eq!(meta[0]["size"], 5);
        assert_eq!(meta[0]["path"], file.to_string_lossy().as_ref());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolves_exe_from_windows_cmd_wrapper() {
        let dir = std::env::temp_dir().join(format!("pigu-cmd-wrap-{}", Uuid::new_v4()));
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = dir.join("Code.exe");
        std::fs::write(&exe, b"stub").unwrap();
        let cmd_file = bin.join("code.cmd");
        let script = "@echo off\r\n\"%~dp0..\\Code.exe\" %*\r\n";

        let resolved = resolve_exe_from_cmd_wrapper(&cmd_file, script);
        assert_eq!(resolved.as_deref(), Some(exe.as_path()));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
