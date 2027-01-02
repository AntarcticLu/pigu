//! Pigu AI Desktop Workspace — Rust + Tauri v2 shell library crate.

#[cfg(not(target_os = "android"))]
mod audio;
#[cfg(not(target_os = "android"))]
mod badge;
#[cfg(not(target_os = "android"))]
mod capture;
#[cfg(not(target_os = "android"))]
mod embeds;
mod error;
#[cfg(not(target_os = "android"))]
mod media_host;
#[cfg(not(target_os = "android"))]
mod native_hub;
#[cfg(not(target_os = "android"))]
mod net_proxy;
#[cfg(not(target_os = "android"))]
mod overlay;
mod plugins;
mod proxy;
#[cfg(not(target_os = "android"))]
mod recording;
mod rpc;
mod secrets;
mod sidecar;
mod ssh;
mod ssh_native;
mod storage;
#[cfg(not(target_os = "android"))]
mod tts_engine;
#[cfg(not(target_os = "android"))]
mod updater;
#[cfg(not(target_os = "android"))]
mod video_engine;
#[cfg(not(target_os = "android"))]
mod wsl;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
#[cfg(target_os = "android")]
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(not(target_os = "android"))]
use serde_json::json;
#[cfg(not(target_os = "android"))]
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
#[cfg(not(target_os = "android"))]
use tauri::utils::config::WindowConfig;
#[cfg(not(target_os = "android"))]
use tauri::{
    DragDropEvent, Emitter, LogicalPosition, LogicalSize, Rect, WebviewBuilder, WebviewEvent,
    WindowBuilder, WindowEvent,
};
use tauri::{Manager, RunEvent, WebviewUrl};
#[cfg(not(target_os = "android"))]
use tracing::warn;
use tracing::{error, info};

#[cfg(not(target_os = "android"))]
use crate::audio::AudioRecorder;
#[cfg(not(target_os = "android"))]
use crate::badge::BadgeHost;
#[cfg(not(target_os = "android"))]
use crate::capture::CaptureHost;
#[cfg(not(target_os = "android"))]
use crate::embeds::EmbedManager;
#[cfg(not(target_os = "android"))]
use crate::media_host::MediaHost;
#[cfg(not(target_os = "android"))]
use crate::native_hub::NativeHub;
#[cfg(not(target_os = "android"))]
use crate::net_proxy::NetProxyHost;
#[cfg(not(target_os = "android"))]
use crate::overlay::OverlayHost;
use crate::plugins::PluginWatcherState;
#[cfg(not(target_os = "android"))]
use crate::recording::RecordingHost;
use crate::rpc::ShellSessionState;
use crate::secrets::SecretsHost;
use crate::sidecar::SidecarManager;
use crate::ssh::SshHost;
use crate::storage::DesktopStorage;
#[cfg(not(target_os = "android"))]
use crate::updater::SelfUpdateManager;
#[cfg(not(target_os = "android"))]
use crate::video_engine::VideoEngineHost;
#[cfg(not(target_os = "android"))]
use crate::wsl::WslHost;

#[cfg(target_os = "android")]
static ANDROID_APP_DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Shared application state managed by Tauri across all IPC commands and window events.
pub struct AppState {
    /// Persistent desktop SQLite store (`state`, `document`, `blob`, `plugin`).
    pub storage: Arc<DesktopStorage>,
    /// Managed Pigu backend sidecar and loopback authenticated reverse proxy.
    pub sidecar: SidecarManager,
    /// Native SSH plugin host (saved hosts, multiplexed tunnels, loopback proxies, askpass).
    pub ssh: SshHost,
    /// Native Windows WSL plugin host (distros, CLI checks, per-distro sidecars & proxies).
    #[cfg(not(target_os = "android"))]
    pub wsl: WslHost,
    /// Native child `WebView` embed registry.
    #[cfg(not(target_os = "android"))]
    pub embeds: EmbedManager,
    /// GitHub Releases self-update version probe and release opener.
    #[cfg(not(target_os = "android"))]
    pub updater: SelfUpdateManager,
    /// Native OS microphone recorder for composer voice input.
    #[cfg(not(target_os = "android"))]
    pub audio: Arc<AudioRecorder>,
    /// Shared authenticated loopback hub for capture streams, overlays, and media surfaces.
    #[cfg(not(target_os = "android"))]
    pub native_hub: Arc<NativeHub>,
    /// Cross-platform native screen/window enumeration and live capture host.
    #[cfg(not(target_os = "android"))]
    pub capture: CaptureHost,
    /// Transparent always-on-top click-through desktop overlay window manager.
    #[cfg(not(target_os = "android"))]
    pub overlay: OverlayHost,
    /// Secure-origin (`http://127.0.0.1`) child `WebView` media surface manager.
    #[cfg(not(target_os = "android"))]
    pub media: MediaHost,
    /// Sandboxed local media recording bundle writer for desktop plugins.
    #[cfg(not(target_os = "android"))]
    pub recording: RecordingHost,
    /// Cross-platform OS Dock / Taskbar unread badge aggregator.
    #[cfg(not(target_os = "android"))]
    pub badge: BadgeHost,
    /// Native OS Keychain / DPAPI / Secret Service store for plugin credentials.
    pub secrets: SecretsHost,
    /// Optional managed proxy core (`mihomo`) and scoped loopback HTTP/WS/TURN relays.
    #[cfg(not(target_os = "android"))]
    pub net_proxy: NetProxyHost,
    /// Native video/audio processing & HTTP Range streaming host (`desktop.video`).
    #[cfg(not(target_os = "android"))]
    pub video: VideoEngineHost,
    /// External GUI plugin directory watcher state for live hot-add/remove/reload sync.
    pub(crate) plugins: PluginWatcherState,
    /// In-memory per-session window, sleep blocker & picker state.
    pub session: ShellSessionState,
}

/// Executes the fast synchronous `SSH_ASKPASS` helper mode when invoked by `ssh`.
#[must_use]
pub fn maybe_run_ssh_askpass() -> Option<ExitCode> {
    #[cfg(not(target_os = "android"))]
    {
        ssh::maybe_run_askpass()
    }
    #[cfg(target_os = "android")]
    {
        None
    }
}

/// Tauri v2 mobile JNI entry point invoked by the generated Android `MainActivity`.
#[cfg(mobile)]
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn mobile_entry() {
    run(tauri::generate_context!());
}

/// Initializes and runs the Tauri v2 desktop/mobile application with the provided generated context.
pub fn run(context: tauri::Context) {
    init_tracing();

    #[cfg(not(target_os = "android"))]
    let builder = build_desktop_builder();

    #[cfg(target_os = "android")]
    let builder = build_android_builder();

    let app = match builder.build(context) {
        Ok(app) => app,
        Err(err) => {
            error!("failed to build Pigu Tauri application: {err}");
            return;
        }
    };

    app.run(|handle, event| {
        #[cfg(target_os = "macos")]
        if let RunEvent::Reopen { .. } = event
            && let Some(win) = handle.get_window("main-window")
        {
            if win.is_minimized().unwrap_or(false) {
                let _ = win.unminimize();
            }
            let _ = win.show();
            let _ = win.set_focus();
        }
        if matches!(event, RunEvent::Exit) {
            shutdown_all_blocking(handle);
        }
    });
}

#[cfg(target_os = "android")]
fn build_android_builder() -> tauri::Builder<tauri::Wry> {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let app_data_dir = app.path().app_data_dir()?;
            let _ = ANDROID_APP_DATA_DIR.set(app_data_dir.clone());
            let db_path = app_data_dir.join("pigu-tauri.db");
            info!(path = %db_path.display(), "opening Pigu Tauri Android storage");
            let storage = Arc::new(DesktopStorage::open(&db_path)?);
            let session = ShellSessionState::load(&storage);
            let ssh = SshHost::new(Arc::clone(&storage));

            app.manage(AppState {
                storage,
                sidecar: SidecarManager::new(),
                ssh,
                secrets: SecretsHost::new(),
                plugins: PluginWatcherState::new(),
                session,
            });

            plugins::spawn_plugin_watcher(app.handle().clone());

            tauri::WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .build()?;

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            rpc::desktop_bootstrap,
            rpc::desktop_start_dragging,
            rpc::desktop_toggle_maximize,
            rpc::desktop_log,
            rpc::desktop_mic_start,
            rpc::desktop_mic_stop,
            rpc::desktop_notify,
            rpc::desktop_rpc,
        ])
}

#[cfg(not(target_os = "android"))]
fn build_desktop_builder() -> tauri::Builder<tauri::Wry> {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .on_webview_event(|webview, event| {
            if webview.label() != "main" {
                return;
            }
            if let WebviewEvent::DragDrop(drop_event) = event {
                handle_main_drag_drop(webview.app_handle(), drop_event);
            }
        })
        .setup(|app| {
            // Build native Pigu menu bar preserving all standard OS Edit shortcuts (`Cmd/Ctrl+C/V/X/A/Z`)
            // across WKWebView inputs, plus Pigu View/Window controls.
            if let Ok(menu) = build_pigu_menu(app.handle()) {
                let _ = app.set_menu(menu);
            } else if let Ok(menu) = Menu::default(app.handle()) {
                let _ = app.set_menu(menu);
            }
            app.on_menu_event(|handle, event| {
                let id = event.id().as_ref();
                if matches!(
                    id,
                    "app.installCli"
                        | "app.relaunch"
                        | "view.reload"
                        | "view.toggleDevTools"
                        | "view.resetZoom"
                        | "view.zoomIn"
                        | "view.zoomOut"
                        | "view.toggleFullscreen"
                        | "window.minimize"
                        | "window.toggleMaximize"
                        | "window.close"
                ) {
                    let state = handle.state::<AppState>();
                    rpc::handle_menu_action(handle, &state, id);
                }
            });

            let db_path = resolve_storage_db_path(app)?;
            info!(path = %db_path.display(), "opening Pigu Tauri desktop storage");
            let storage = Arc::new(DesktopStorage::open(&db_path)?);
            let saved_bounds = rpc::load_saved_window_bounds(&storage);
            let session = ShellSessionState::load(&storage);
            let initial_zoom = session.initial_zoom();
            let ssh = SshHost::new(Arc::clone(&storage));
            let wsl = WslHost::new(Arc::clone(&storage));
            let net_proxy = NetProxyHost::new(Arc::clone(&storage));
            let video = VideoEngineHost::new(Arc::clone(&storage));
            let native_hub = Arc::new(NativeHub::new());
            let capture = CaptureHost::new(Arc::clone(&native_hub));
            let overlay = OverlayHost::new(Arc::clone(&native_hub));
            let media = MediaHost::new(Arc::clone(&native_hub));

            app.manage(AppState {
                storage,
                sidecar: SidecarManager::new(),
                ssh,
                wsl,
                embeds: EmbedManager::new(),
                updater: SelfUpdateManager::new(),
                audio: Arc::new(AudioRecorder::new()),
                native_hub,
                capture,
                overlay,
                media,
                recording: RecordingHost::new(),
                badge: BadgeHost::new(),
                secrets: SecretsHost::new(),
                net_proxy,
                video,
                plugins: PluginWatcherState::new(),
                session,
            });

            app.state::<AppState>()
                .wsl
                .start_configured_servers(app.handle());
            plugins::spawn_plugin_watcher(app.handle().clone());

            let width = saved_bounds.as_ref().map_or(1360.0, |b| b.width);
            let height = saved_bounds.as_ref().map_or(820.0, |b| b.height);
            let has_saved_pos = saved_bounds
                .as_ref()
                .is_some_and(|b| b.x.is_some() && b.y.is_some());

            let mut win_config = WindowConfig {
                label: "main-window".into(),
                title: "Pigu".into(),
                width,
                height,
                x: saved_bounds.as_ref().and_then(|b| b.x),
                y: saved_bounds.as_ref().and_then(|b| b.y),
                min_width: Some(420.0),
                min_height: Some(360.0),
                center: !has_saved_pos,
                ..WindowConfig::default()
            };
            #[cfg(target_os = "macos")]
            {
                win_config.title_bar_style = tauri::TitleBarStyle::Overlay;
                win_config.hidden_title = true;
                // Align macOS traffic lights horizontally with the compact 36px sidebar header
                // (`8px` top shell inset + `18px` half-header = `26pt` center Y; empirically verified
                // on macOS with tao `inset_traffic_lights`: y=24 -> 21.75pt, y=28 -> 29.75pt, y=26 -> 25.75pt).
                win_config.traffic_light_position =
                    Some(tauri::utils::config::LogicalPosition { x: 16.0, y: 26.0 });
            }
            #[cfg(target_os = "windows")]
            {
                // Frameless window with native Win11 shadow/rounded corners so Pigu renders a
                // single unified titlebar matching `titlebar.tsx`'s reserved 38px x 138px region.
                win_config.decorations = false;
                win_config.shadow = true;
            }

            let window = WindowBuilder::from_config(app, &win_config)?.build()?;
            if saved_bounds.as_ref().is_some_and(|b| b.maximized) {
                let _ = window.maximize();
            }

            // Always size the root webview to the window's actual post-build inner size
            // (macOS may clamp requested height to the visible screen area).
            let scale = window.scale_factor().unwrap_or(1.0);
            let actual_size = window.inner_size().map_or_else(
                |_| LogicalSize::new(width, height),
                |s| s.to_logical::<f64>(scale),
            );

            let main_webview = window.add_child(
                WebviewBuilder::new("main", WebviewUrl::App("index.html".into())).auto_resize(),
                LogicalPosition::new(0.0, 0.0),
                actual_size,
            )?;
            if (initial_zoom - 1.0).abs() > f64::EPSILON {
                let _ = main_webview.set_zoom(initial_zoom);
            }

            let app_handle = app.handle().clone();
            let last_fullscreen =
                Arc::new(AtomicBool::new(window.is_fullscreen().unwrap_or(false)));
            window.on_window_event(move |event| match event {
                WindowEvent::Resized(physical) => {
                    if let Some(win) = app_handle.get_window("main-window") {
                        if let Some(webview) = app_handle.get_webview("main") {
                            let scale = win.scale_factor().unwrap_or(1.0);
                            let logical = physical.to_logical::<f64>(scale);
                            let _ = webview.set_bounds(Rect {
                                position: LogicalPosition::new(0.0, 0.0).into(),
                                size: logical.into(),
                            });
                        }
                        if let Ok(is_full) = win.is_fullscreen()
                            && last_fullscreen.swap(is_full, Ordering::Relaxed) != is_full
                        {
                            let _ = app_handle.emit_to(
                                "main",
                                "desktop-event",
                                json!({ "_tag": "WindowFullscreenChanged", "fullscreen": is_full }),
                            );
                        }
                        persist_main_window_bounds(&app_handle, &win);
                    }
                }
                WindowEvent::Moved(_) => {
                    if let Some(win) = app_handle.get_window("main-window") {
                        persist_main_window_bounds(&app_handle, &win);
                    }
                }
                WindowEvent::Focused(focused) => {
                    if *focused {
                        let state = app_handle.state::<AppState>();
                        state.plugins.sync_if_changed(&app_handle, &state.storage);
                    }
                    let _ = app_handle.emit_to(
                        "main",
                        "desktop-event",
                        json!({ "_tag": "WindowFocusChanged", "focused": *focused }),
                    );
                }
                #[cfg(target_os = "macos")]
                WindowEvent::CloseRequested { api, .. } => {
                    if let Some(win) = app_handle.get_window("main-window") {
                        let has_secondary = app_handle
                            .webview_windows()
                            .keys()
                            .any(|label| label != "main-window")
                            || app_handle
                                .windows()
                                .keys()
                                .any(|label| label != "main-window");
                        if has_secondary {
                            api.prevent_close();
                            let _ = win.hide();
                        }
                    }
                }
                _ => {}
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            rpc::desktop_bootstrap,
            rpc::desktop_start_dragging,
            rpc::desktop_toggle_maximize,
            rpc::desktop_log,
            rpc::desktop_mic_start,
            rpc::desktop_mic_stop,
            rpc::desktop_notify,
            rpc::desktop_rpc,
        ])
}

static SHUTDOWN_STARTED: AtomicBool = AtomicBool::new(false);

/// Idempotently shuts down all desktop child processes, network proxies, and OS state before exit
/// or relaunch (safe to await from async commands and RPC handlers).
pub(crate) async fn shutdown_all_async(handle: &tauri::AppHandle) {
    if SHUTDOWN_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let state = handle.state::<AppState>();
    #[cfg(not(target_os = "android"))]
    {
        state.audio.stop_all();
        state.recording.close_all();
        state.overlay.shutdown(handle);
        state.media.shutdown(handle, &state.embeds);
        state.video.shutdown().await;
        state.net_proxy.shutdown().await;
        state.capture.shutdown().await;
        state.native_hub.shutdown().await;
        state.wsl.shutdown().await;
    }
    state.session.shutdown();
    state.ssh.shutdown().await;
    state.sidecar.shutdown().await;
}

/// Synchronous wrapper for `RunEvent::Exit`.
pub(crate) fn shutdown_all_blocking(handle: &tauri::AppHandle) {
    if SHUTDOWN_STARTED.load(Ordering::SeqCst) {
        return;
    }
    tauri::async_runtime::block_on(shutdown_all_async(handle));
}

/// Sweeps any orphaned native child `WebViews` / overlays docked to `main-window` (used on reload
/// and fresh `desktop_bootstrap`).
pub(crate) fn reset_main_window_surfaces(handle: &tauri::AppHandle) {
    #[cfg(not(target_os = "android"))]
    {
        let state = handle.state::<AppState>();
        state.media.shutdown(handle, &state.embeds);
        state.embeds.destroy_all(handle);
        state.overlay.shutdown(handle);
    }
    #[cfg(target_os = "android")]
    let _ = handle;
}

/// Resolves the active user's home directory safely across Unix, Android, and Windows
/// (`USERPROFILE` first on Windows so Git Bash / MSYS POSIX `HOME` values do not break paths,
/// and app-private data directory on Android).
pub(crate) fn resolve_user_home_dir() -> Option<PathBuf> {
    #[cfg(target_os = "android")]
    {
        if let Some(dir) = ANDROID_APP_DATA_DIR.get() {
            return Some(dir.clone());
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
    #[cfg(windows)]
    {
        fn strip_windows_extended_prefix(path: &str) -> String {
            if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
                return format!(r"\\{unc}");
            }
            path.strip_prefix(r"\\?\").unwrap_or(path).to_owned()
        }

        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(strip_windows_extended_prefix(
                &profile.to_string_lossy(),
            )));
        }
        if let (Some(drive), Some(path)) = (
            std::env::var_os("HOMEDRIVE").filter(|v| !v.is_empty()),
            std::env::var_os("HOMEPATH").filter(|v| !v.is_empty()),
        ) {
            let mut combined = drive;
            combined.push(path);
            return Some(PathBuf::from(strip_windows_extended_prefix(
                &combined.to_string_lossy(),
            )));
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_dir() || !p.to_string_lossy().starts_with('/'))
    }
    #[cfg(not(any(windows, target_os = "android")))]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
            .map(PathBuf::from)
    }
}

#[cfg(not(target_os = "android"))]
fn persist_main_window_bounds(app: &tauri::AppHandle, win: &tauri::Window) {
    if win.is_minimized().unwrap_or(false) || win.is_fullscreen().unwrap_or(false) {
        return;
    }
    let scale = win.scale_factor().unwrap_or(1.0);
    let Ok(size) = win.inner_size() else {
        return;
    };
    let logical_size = size.to_logical::<f64>(scale);
    if logical_size.width < 420.0 || logical_size.height < 360.0 {
        return;
    }
    let pos = win
        .outer_position()
        .ok()
        .map(|p| p.to_logical::<f64>(scale));
    let maximized = win.is_maximized().unwrap_or(false);
    let state = app.state::<AppState>();
    rpc::save_window_bounds(
        &state.storage,
        &rpc::SavedWindowBounds {
            x: pos.map(|p| p.x),
            y: pos.map(|p| p.y),
            width: logical_size.width,
            height: logical_size.height,
            maximized,
        },
    );
}

#[cfg(not(target_os = "android"))]
fn build_pigu_menu(app: &tauri::AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let install_cli = MenuItem::with_id(
        app,
        "app.installCli",
        "Install Pigu CLI",
        true,
        None::<&str>,
    )?;
    let relaunch = MenuItem::with_id(app, "app.relaunch", "Relaunch Pigu", true, None::<&str>)?;
    let reload = MenuItem::with_id(app, "view.reload", "Reload", true, Some("CmdOrCtrl+R"))?;
    let reset_zoom = MenuItem::with_id(
        app,
        "view.resetZoom",
        "Actual Size",
        true,
        Some("CmdOrCtrl+0"),
    )?;
    let zoom_in = MenuItem::with_id(app, "view.zoomIn", "Zoom In", true, Some("CmdOrCtrl+="))?;
    let zoom_out = MenuItem::with_id(app, "view.zoomOut", "Zoom Out", true, Some("CmdOrCtrl+-"))?;
    let fullscreen = MenuItem::with_id(
        app,
        "view.toggleFullscreen",
        "Toggle Fullscreen",
        true,
        None::<&str>,
    )?;

    let app_sub = Submenu::with_items(
        app,
        "Pigu",
        true,
        &[
            &PredefinedMenuItem::about(app, Some("About Pigu"), None)?,
            &PredefinedMenuItem::separator(app)?,
            &install_cli,
            &relaunch,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::hide(app, None)?,
            &PredefinedMenuItem::hide_others(app, None)?,
            &PredefinedMenuItem::show_all(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::quit(app, None)?,
        ],
    )?;

    let edit_sub = Submenu::with_items(
        app,
        "Edit",
        true,
        &[
            &PredefinedMenuItem::undo(app, None)?,
            &PredefinedMenuItem::redo(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::cut(app, None)?,
            &PredefinedMenuItem::copy(app, None)?,
            &PredefinedMenuItem::paste(app, None)?,
            &PredefinedMenuItem::select_all(app, None)?,
        ],
    )?;

    let view_sub = Submenu::with_items(
        app,
        "View",
        true,
        &[
            &reload,
            &PredefinedMenuItem::separator(app)?,
            &reset_zoom,
            &zoom_in,
            &zoom_out,
            &PredefinedMenuItem::separator(app)?,
            &fullscreen,
        ],
    )?;

    let window_sub = Submenu::with_items(
        app,
        "Window",
        true,
        &[
            &PredefinedMenuItem::minimize(app, None)?,
            &PredefinedMenuItem::maximize(app, None)?,
            &PredefinedMenuItem::close_window(app, None)?,
        ],
    )?;

    Menu::with_items(app, &[&app_sub, &edit_sub, &view_sub, &window_sub])
}

#[cfg(not(target_os = "android"))]
fn handle_main_drag_drop(app: &tauri::AppHandle, event: &DragDropEvent) {
    match event {
        DragDropEvent::Enter { .. } => {
            let _ = app.emit_to("main", "pigu-drag-enter", json!({}));
        }
        DragDropEvent::Leave => {
            let _ = app.emit_to("main", "pigu-drag-leave", json!({}));
        }
        DragDropEvent::Drop { paths, position } => {
            let raw_paths: Vec<String> = paths
                .iter()
                .filter(|p| p.exists())
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            if !raw_paths.is_empty() {
                let _ = app.emit_to(
                    "main",
                    "pigu-path-drop",
                    json!({
                        "paths": raw_paths,
                        "x": position.x,
                        "y": position.y,
                    }),
                );
            }

            let files: Vec<PathBuf> = paths.iter().filter(|p| p.is_file()).cloned().collect();
            if files.is_empty() {
                let _ = app.emit_to("main", "pigu-drag-leave", json!({}));
                return;
            }
            let state = app.state::<AppState>();
            match state.session.authorize_picked_files(files) {
                Ok((token, files_meta)) => {
                    let _ = app.emit_to(
                        "main",
                        "pigu-file-drop",
                        json!({
                            "token": token,
                            "files": files_meta,
                            "x": position.x,
                            "y": position.y,
                        }),
                    );
                }
                Err(err) => {
                    warn!("failed authorizing dropped files: {err}");
                    let _ = app.emit_to("main", "pigu-drag-leave", json!({}));
                }
            }
        }
        _ => {}
    }
}

#[cfg(not(target_os = "android"))]
fn resolve_storage_db_path(app: &tauri::App) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let base_dir = app.path().app_data_dir()?;
    Ok(base_dir.join("pigu-tauri.db"))
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        tracing_subscriber::EnvFilter::new("info,pigu_desktop_tauri_lib=debug")
    });
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}
