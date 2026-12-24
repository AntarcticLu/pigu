//! Generic transparent always-on-top click-through desktop overlay window manager.
//!
//! Enables plugins (such as live screen-annotation layers, focus/spotlight tools, or floating
//! desktop HUDs) to open frameless transparent `WebviewWindow` overlays positioned over any
//! physical display, toggle cursor click-through dynamically, and exchange real-time JSON messages
//! over `NativeHub`'s authenticated loopback WebSocket without exposing Tauri IPC globals.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, WindowEvent,
};
use tracing::{info, warn};
use uuid::Uuid;

use crate::error::{DesktopError, DesktopResult};
use crate::native_hub::{BridgeControlHandler, BridgeKind, NativeHub};

const HIT_TEST_POLL_MS: u64 = 25;
const HIT_TEST_PADDING_PX: f64 = 6.0;
const DISPLAY_GEOMETRY_TOLERANCE_PX: f64 = 12.0;

/// Logical geometry and identity of a host display returned by `listDisplays`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DisplayInfo {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) screen_index: usize,
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
    pub(crate) scale_factor: f64,
    pub(crate) is_primary: bool,
}

/// Window-local logical rectangle that stays clickable while the overlay is in passthrough mode.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OverlayRect {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
}

/// Optional display geometry hint (e.g. from `desktop.capture.listSources`) for multi-monitor alignment.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DisplayBoundsHint {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    #[serde(default)]
    scale_factor: Option<f64>,
    #[serde(default)]
    is_primary: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenOverlayRequest {
    html: String,
    #[serde(default)]
    display_id: Option<String>,
    #[serde(default)]
    screen_index: Option<usize>,
    #[serde(default)]
    target_bounds: Option<DisplayBoundsHint>,
    #[serde(default)]
    ignore_mouse: Option<bool>,
    #[serde(default)]
    always_on_top: Option<bool>,
    #[serde(default)]
    visible_on_all_workspaces: Option<bool>,
    #[serde(default)]
    content_protected: Option<bool>,
    #[serde(default)]
    title: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetIgnoreMouseRequest {
    id: String,
    ignore: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetInteractiveRectsRequest {
    id: String,
    #[serde(default)]
    rects: Vec<OverlayRect>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetDisplayRequest {
    id: String,
    #[serde(default)]
    display_id: Option<String>,
    #[serde(default)]
    screen_index: Option<usize>,
    #[serde(default)]
    target_bounds: Option<DisplayBoundsHint>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendOverlayRequest {
    id: String,
    payload: Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CloseOverlayRequest {
    id: String,
}

struct OverlayHitState {
    base_ignore_mouse: bool,
    effective_ignore_mouse: bool,
    interactive_rects: Vec<OverlayRect>,
}

struct ActiveOverlay {
    label: String,
    hit_state: Arc<Mutex<OverlayHitState>>,
    stop_hit_test: Arc<AtomicBool>,
}

/// Tracks open transparent overlay windows managed on behalf of desktop plugins.
pub struct OverlayHost {
    hub: Arc<NativeHub>,
    overlays: Arc<Mutex<HashMap<String, ActiveOverlay>>>,
}

impl OverlayHost {
    /// Creates an idle overlay host backed by the shared [`NativeHub`].
    #[must_use]
    pub fn new(hub: Arc<NativeHub>) -> Self {
        Self {
            hub,
            overlays: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Dispatches `PluginCall` methods under `ipc = "desktop.overlay"`.
    pub(crate) async fn handle_call(
        &self,
        app: &AppHandle,
        method: &str,
        input: Value,
    ) -> DesktopResult<Value> {
        match method {
            "listDisplays" => {
                let displays = enumerate_displays(app)?;
                Ok(serde_json::to_value(displays)?)
            }
            "open" => {
                let req: OpenOverlayRequest = serde_json::from_value(input)?;
                self.open_overlay(app, req).await
            }
            "setIgnoreMouse" => {
                let req: SetIgnoreMouseRequest = serde_json::from_value(input)?;
                self.set_ignore_mouse(app, &req.id, req.ignore)?;
                Ok(Value::Null)
            }
            "setInteractiveRects" => {
                let req: SetInteractiveRectsRequest = serde_json::from_value(input)?;
                self.set_interactive_rects(app, &req.id, req.rects)?;
                Ok(Value::Null)
            }
            "setDisplay" => {
                let req: SetDisplayRequest = serde_json::from_value(input)?;
                let info = self.move_to_display(
                    app,
                    &req.id,
                    req.display_id.as_deref(),
                    req.screen_index,
                    req.target_bounds,
                )?;
                Ok(serde_json::to_value(info)?)
            }
            "send" => {
                let req: SendOverlayRequest = serde_json::from_value(input)?;
                let delivered = self.hub.send_bridge_message(&req.id, &req.payload)?;
                Ok(json!({ "delivered": delivered }))
            }
            "close" => {
                let req: CloseOverlayRequest = serde_json::from_value(input)?;
                self.close_overlay(app, &req.id);
                Ok(Value::Null)
            }
            "closeAll" => {
                self.shutdown(app);
                Ok(Value::Null)
            }
            other => Err(DesktopError::Plugin {
                code: "method".into(),
                message: format!("unknown desktop.overlay method `{other}`"),
            }),
        }
    }

    async fn open_overlay(&self, app: &AppHandle, req: OpenOverlayRequest) -> DesktopResult<Value> {
        let displays = enumerate_displays(app)?;
        let target = select_display(
            &displays,
            req.display_id.as_deref(),
            req.screen_index,
            req.target_bounds,
        )
        .ok_or_else(|| {
            DesktopError::Sidecar("no host displays available for overlay".into())
        })?;

        let id = Uuid::new_v4().to_string();
        let label = format!("pigu-overlay-{}", &id[..12]);
        let ignore_mouse = req.ignore_mouse.unwrap_or(true);
        let always_on_top = req.always_on_top.unwrap_or(true);
        let visible_on_all_workspaces = req.visible_on_all_workspaces.unwrap_or(true);
        let content_protected = req.content_protected.unwrap_or(true);
        let title = req
            .title
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map_or_else(|| label.clone(), str::to_owned);

        let hit_state = Arc::new(Mutex::new(OverlayHitState {
            base_ignore_mouse: ignore_mouse,
            effective_ignore_mouse: ignore_mouse,
            interactive_rects: Vec::new(),
        }));
        let stop_hit_test = Arc::new(AtomicBool::new(false));

        let control_handler = build_overlay_control_handler(
            app.clone(),
            label.clone(),
            Arc::clone(&hit_state),
        );

        let registered = self
            .hub
            .register_bridge_with_control(
                app.clone(),
                &id,
                BridgeKind::Overlay,
                &req.html,
                Some(label.clone()),
                Some(control_handler),
            )
            .await?;

        let parsed_url = url::Url::parse(&registered.http_url).map_err(|err| {
            self.hub.unregister_bridge(&id);
            DesktopError::InvalidArgument(format!("invalid overlay url: {err}"))
        })?;

        let builder = WebviewWindowBuilder::new(app, &label, WebviewUrl::External(parsed_url))
            .title(&title)
            .decorations(false)
            .shadow(false)
            .transparent(true)
            .content_protected(content_protected)
            .accept_first_mouse(true)
            .always_on_top(always_on_top)
            .visible_on_all_workspaces(visible_on_all_workspaces)
            .skip_taskbar(true)
            .resizable(false)
            .position(target.x, target.y)
            .inner_size(target.width, target.height)
            .focused(!ignore_mouse);

        let window = match builder.build() {
            Ok(win) => win,
            Err(err) => {
                self.hub.unregister_bridge(&id);
                return Err(DesktopError::Tauri(err));
            }
        };

        if let Err(err) = window.set_ignore_cursor_events(ignore_mouse) {
            warn!(label = %label, "failed setting overlay ignore_cursor_events: {err}");
        }

        {
            let mut guard = self
                .overlays
                .lock()
                .map_err(|_| DesktopError::Sidecar("overlay registry mutex poisoned".into()))?;
            guard.insert(
                id.clone(),
                ActiveOverlay {
                    label: label.clone(),
                    hit_state: Arc::clone(&hit_state),
                    stop_hit_test: Arc::clone(&stop_hit_test),
                },
            );
        }

        spawn_hit_test_loop(
            app.clone(),
            label.clone(),
            Arc::clone(&hit_state),
            Arc::clone(&stop_hit_test),
        );

        let overlays_cleanup = Arc::clone(&self.overlays);
        let hub_cleanup = Arc::clone(&self.hub);
        let app_cleanup = app.clone();
        let id_cleanup = id.clone();
        let stop_cleanup = Arc::clone(&stop_hit_test);
        window.on_window_event(move |event| {
            if matches!(event, WindowEvent::Destroyed) {
                stop_cleanup.store(true, Ordering::SeqCst);
                if let Ok(mut guard) = overlays_cleanup.lock() {
                    guard.remove(&id_cleanup);
                }
                hub_cleanup.unregister_bridge(&id_cleanup);
                let _ = app_cleanup.emit_to(
                    "main",
                    "desktop-event",
                    json!({
                        "_tag": "PluginEvent",
                        "ipc": "desktop.overlay",
                        "name": "closed",
                        "data": { "id": id_cleanup },
                    }),
                );
            }
        });

        info!(
            id = %id,
            label = %label,
            display = %target.name,
            width = target.width,
            height = target.height,
            ignore_mouse,
            content_protected,
            "opened transparent desktop overlay window"
        );

        Ok(json!({
            "id": id,
            "label": label,
            "displayId": target.id,
            "screenIndex": target.screen_index,
            "x": target.x,
            "y": target.y,
            "width": target.width,
            "height": target.height,
            "scaleFactor": target.scale_factor,
            "ignoreMouse": ignore_mouse,
            "contentProtected": content_protected,
        }))
    }

    fn set_ignore_mouse(&self, app: &AppHandle, id: &str, ignore: bool) -> DesktopResult<()> {
        let entry = {
            let guard = self
                .overlays
                .lock()
                .map_err(|_| DesktopError::Sidecar("overlay registry mutex poisoned".into()))?;
            guard
                .get(id)
                .map(|item| (item.label.clone(), Arc::clone(&item.hit_state)))
        };
        if let Some((label, hit_state)) = entry {
            update_base_ignore_mouse(app, &label, &hit_state, ignore);
        }
        Ok(())
    }

    fn set_interactive_rects(
        &self,
        app: &AppHandle,
        id: &str,
        rects: Vec<OverlayRect>,
    ) -> DesktopResult<()> {
        let entry = {
            let guard = self
                .overlays
                .lock()
                .map_err(|_| DesktopError::Sidecar("overlay registry mutex poisoned".into()))?;
            guard
                .get(id)
                .map(|item| (item.label.clone(), Arc::clone(&item.hit_state)))
        };
        if let Some((label, hit_state)) = entry {
            update_interactive_rects(app, &label, &hit_state, rects);
        }
        Ok(())
    }

    fn move_to_display(
        &self,
        app: &AppHandle,
        id: &str,
        display_id: Option<&str>,
        screen_index: Option<usize>,
        target_bounds: Option<DisplayBoundsHint>,
    ) -> DesktopResult<DisplayInfo> {
        let displays = enumerate_displays(app)?;
        let target = select_display(&displays, display_id, screen_index, target_bounds)
            .ok_or_else(|| DesktopError::InvalidArgument("requested display not found".into()))?;

        let label = {
            let guard = self
                .overlays
                .lock()
                .map_err(|_| DesktopError::Sidecar("overlay registry mutex poisoned".into()))?;
            guard
                .get(id)
                .map(|entry| entry.label.clone())
                .ok_or_else(|| DesktopError::InvalidArgument(format!("overlay `{id}` not found")))?
        };

        if let Some(win) = app.get_webview_window(&label) {
            win.set_position(tauri::Position::Logical(LogicalPosition::new(
                target.x, target.y,
            )))?;
            win.set_size(tauri::Size::Logical(LogicalSize::new(
                target.width,
                target.height,
            )))?;
        }
        Ok(target)
    }

    fn close_overlay(&self, app: &AppHandle, id: &str) {
        self.hub.unregister_bridge(id);
        let removed = self
            .overlays
            .lock()
            .ok()
            .and_then(|mut guard| guard.remove(id));
        if let Some(entry) = removed {
            entry.stop_hit_test.store(true, Ordering::SeqCst);
            if let Some(win) = app.get_webview_window(&entry.label) {
                let _ = win.close();
            }
        }
    }

    /// Closes all active overlay windows cleanly before application exit.
    pub fn shutdown(&self, app: &AppHandle) {
        let ids: Vec<String> = self
            .overlays
            .lock()
            .map(|guard| guard.keys().cloned().collect())
            .unwrap_or_default();
        for id in ids {
            self.close_overlay(app, &id);
        }
    }
}

fn build_overlay_control_handler(
    app: AppHandle,
    label: String,
    hit_state: Arc<Mutex<OverlayHitState>>,
) -> BridgeControlHandler {
    Arc::new(move |control, payload| match control {
        "setIgnoreMouse" => {
            let ignore = payload
                .get("ignore")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            update_base_ignore_mouse(&app, &label, &hit_state, ignore);
        }
        "setInteractiveRects" => {
            let rects = payload
                .get("rects")
                .cloned()
                .and_then(|v| serde_json::from_value::<Vec<OverlayRect>>(v).ok())
                .unwrap_or_default();
            update_interactive_rects(&app, &label, &hit_state, rects);
        }
        "focus" => {
            if let Some(win) = app.get_webview_window(&label) {
                let _ = win.set_focus();
            }
        }
        "close" => {
            if let Some(win) = app.get_webview_window(&label) {
                let _ = win.close();
            }
        }
        _ => {}
    })
}

fn update_base_ignore_mouse(
    app: &AppHandle,
    label: &str,
    hit_state: &Arc<Mutex<OverlayHitState>>,
    ignore: bool,
) {
    if let Ok(mut state) = hit_state.lock() {
        state.base_ignore_mouse = ignore;
    }
    evaluate_hit_test_once(app, label, hit_state);
}

fn update_interactive_rects(
    app: &AppHandle,
    label: &str,
    hit_state: &Arc<Mutex<OverlayHitState>>,
    rects: Vec<OverlayRect>,
) {
    let cleaned: Vec<OverlayRect> = rects
        .into_iter()
        .filter(|r| {
            r.x.is_finite()
                && r.y.is_finite()
                && r.width.is_finite()
                && r.height.is_finite()
                && r.width > 0.0
                && r.height > 0.0
        })
        .collect();
    if let Ok(mut state) = hit_state.lock() {
        state.interactive_rects = cleaned;
    }
    evaluate_hit_test_once(app, label, hit_state);
}

fn spawn_hit_test_loop(
    app: AppHandle,
    label: String,
    hit_state: Arc<Mutex<OverlayHitState>>,
    stop: Arc<AtomicBool>,
) {
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(HIT_TEST_POLL_MS));
        while !stop.load(Ordering::Relaxed) {
            interval.tick().await;
            if stop.load(Ordering::Relaxed) {
                break;
            }
            if app.get_webview_window(&label).is_none() {
                break;
            }
            evaluate_hit_test_once(&app, &label, &hit_state);
        }
    });
}

fn evaluate_hit_test_once(app: &AppHandle, label: &str, hit_state: &Arc<Mutex<OverlayHitState>>) {
    let Some(win) = app.get_webview_window(label) else {
        return;
    };

    let (base_ignore, current_effective, rects) = {
        let Ok(state) = hit_state.lock() else {
            return;
        };
        (
            state.base_ignore_mouse,
            state.effective_ignore_mouse,
            state.interactive_rects.clone(),
        )
    };

    let desired_ignore = if !base_ignore {
        false
    } else if rects.is_empty() {
        true
    } else if let Some((local_x, local_y)) = read_cursor_in_window_local(app, &win) {
        !point_in_any_rect(local_x, local_y, &rects, HIT_TEST_PADDING_PX)
    } else {
        true
    };

    if desired_ignore == current_effective {
        return;
    }

    if win.set_ignore_cursor_events(desired_ignore).is_ok()
        && let Ok(mut state) = hit_state.lock()
    {
        state.effective_ignore_mouse = desired_ignore;
    }
}

fn read_cursor_in_window_local(app: &AppHandle, win: &WebviewWindow) -> Option<(f64, f64)> {
    let cursor = win.cursor_position().ok()?;
    let win_pos = win.inner_position().ok()?;
    let win_scale = win.scale_factor().ok()?.max(0.5);
    let primary_scale = app
        .primary_monitor()
        .ok()
        .flatten()
        .map_or(win_scale, |m| m.scale_factor().max(0.5));
    Some(cursor_to_window_local(
        cursor.x,
        cursor.y,
        f64::from(win_pos.x),
        f64::from(win_pos.y),
        win_scale,
        primary_scale,
        cfg!(target_os = "macos"),
    ))
}

fn cursor_to_window_local(
    cursor_phys_x: f64,
    cursor_phys_y: f64,
    win_phys_x: f64,
    win_phys_y: f64,
    win_scale: f64,
    primary_scale: f64,
    is_macos: bool,
) -> (f64, f64) {
    if is_macos {
        // On macOS, `tao::cursor_position` scales global logical points by `primary_scale`,
        // while `inner_position` scales the window's logical origin by `win_scale`.
        let cursor_logical_x = cursor_phys_x / primary_scale;
        let cursor_logical_y = cursor_phys_y / primary_scale;
        let win_logical_x = win_phys_x / win_scale;
        let win_logical_y = win_phys_y / win_scale;
        return (
            cursor_logical_x - win_logical_x,
            cursor_logical_y - win_logical_y,
        );
    }
    (
        (cursor_phys_x - win_phys_x) / win_scale,
        (cursor_phys_y - win_phys_y) / win_scale,
    )
}

fn point_in_any_rect(x: f64, y: f64, rects: &[OverlayRect], padding: f64) -> bool {
    rects.iter().any(|r| {
        r.width > 0.0
            && r.height > 0.0
            && x >= r.x - padding
            && x <= r.x + r.width + padding
            && y >= r.y - padding
            && y <= r.y + r.height + padding
    })
}

fn enumerate_displays(app: &AppHandle) -> DesktopResult<Vec<DisplayInfo>> {
    let primary = app.primary_monitor().ok().flatten();
    let primary_pos = primary.as_ref().map(|m| *m.position());
    let primary_name = primary.as_ref().and_then(|m| m.name().cloned());

    let monitors = app.available_monitors()?;
    let mut out = Vec::with_capacity(monitors.len());
    for (idx, monitor) in monitors.into_iter().enumerate() {
        let scale = monitor.scale_factor().max(0.5);
        let pos = monitor.position();
        let size = monitor.size();
        let logical_pos = pos.to_logical::<f64>(scale);
        let logical_size = size.to_logical::<f64>(scale);
        let name = monitor
            .name()
            .cloned()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("Display {}", idx + 1));
        let is_primary = primary_pos.is_some_and(|p| p == *pos)
            && primary_name
                .as_deref()
                .is_none_or(|pn| monitor.name().map(String::as_str) == Some(pn));

        out.push(DisplayInfo {
            id: format!("display:{idx}"),
            name,
            screen_index: idx,
            x: logical_pos.x,
            y: logical_pos.y,
            width: logical_size.width,
            height: logical_size.height,
            scale_factor: scale,
            is_primary,
        });
    }
    Ok(out)
}

fn select_display(
    displays: &[DisplayInfo],
    display_id: Option<&str>,
    screen_index: Option<usize>,
    target_bounds: Option<DisplayBoundsHint>,
) -> Option<DisplayInfo> {
    if let Some(wanted_id) = display_id
        && let Some(found) = displays
            .iter()
            .find(|d| d.id == wanted_id || d.name == wanted_id)
    {
        return Some(found.clone());
    }
    if let Some(hint) = target_bounds
        && let Some(found) = displays.iter().find(|d| display_matches_hint(d, hint))
    {
        return Some(found.clone());
    }
    if let Some(idx) = screen_index
        && let Some(found) = displays.get(idx)
    {
        return Some(found.clone());
    }
    if target_bounds.and_then(|h| h.is_primary) == Some(true)
        && let Some(primary) = displays.iter().find(|d| d.is_primary)
    {
        return Some(primary.clone());
    }
    displays
        .iter()
        .find(|d| d.is_primary)
        .or_else(|| displays.first())
        .cloned()
}

fn display_matches_hint(display: &DisplayInfo, hint: DisplayBoundsHint) -> bool {
    let tol = DISPLAY_GEOMETRY_TOLERANCE_PX;
    let logical_match = (display.x - hint.x).abs() <= tol
        && (display.y - hint.y).abs() <= tol
        && (display.width - hint.width).abs() <= tol
        && (display.height - hint.height).abs() <= tol;
    if logical_match {
        return true;
    }
    let scale = hint.scale_factor.unwrap_or(display.scale_factor).max(0.5);
    let phys_x = display.x * scale;
    let phys_y = display.y * scale;
    let phys_w = display.width * scale;
    let phys_h = display.height * scale;
    (phys_x - hint.x).abs() <= tol * scale
        && (phys_y - hint.y).abs() <= tol * scale
        && (phys_w - hint.width).abs() <= tol * scale
        && (phys_h - hint.height).abs() <= tol * scale
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn selects_display_by_id_bounds_index_then_primary() {
        let displays = vec![
            DisplayInfo {
                id: "display:0".into(),
                name: "Built-in".into(),
                screen_index: 0,
                x: 0.0,
                y: 0.0,
                width: 1512.0,
                height: 982.0,
                scale_factor: 2.0,
                is_primary: true,
            },
            DisplayInfo {
                id: "display:1".into(),
                name: "Studio Display".into(),
                screen_index: 1,
                x: 1512.0,
                y: 0.0,
                width: 2560.0,
                height: 1440.0,
                scale_factor: 2.0,
                is_primary: false,
            },
        ];

        assert_eq!(
            select_display(&displays, Some("display:1"), None, None)
                .unwrap()
                .screen_index,
            1
        );
        assert_eq!(
            select_display(&displays, None, Some(1), None)
                .unwrap()
                .name,
            "Studio Display"
        );
        // Geometry hint wins over mismatched screen_index (e.g. xcap vs tao monitor order).
        assert_eq!(
            select_display(
                &displays,
                None,
                Some(0),
                Some(DisplayBoundsHint {
                    x: 1512.0,
                    y: 0.0,
                    width: 2560.0,
                    height: 1440.0,
                    scale_factor: Some(2.0),
                    is_primary: Some(false),
                })
            )
            .unwrap()
            .screen_index,
            1
        );
        // Physical-pixel bounds hint (Windows DPI) matches logical monitor too.
        assert_eq!(
            select_display(
                &displays,
                None,
                None,
                Some(DisplayBoundsHint {
                    x: 3024.0,
                    y: 0.0,
                    width: 5120.0,
                    height: 2880.0,
                    scale_factor: Some(2.0),
                    is_primary: Some(false),
                })
            )
            .unwrap()
            .screen_index,
            1
        );
        assert_eq!(
            select_display(&displays, Some("missing"), None, None)
                .unwrap()
                .screen_index,
            0
        );
    }

    #[test]
    fn hit_tests_interactive_rects_with_padding() {
        let rects = [OverlayRect {
            x: 500.0,
            y: 40.0,
            width: 280.0,
            height: 40.0,
        }];
        assert!(point_in_any_rect(640.0, 60.0, &rects, 6.0));
        assert!(point_in_any_rect(495.0, 35.0, &rects, 6.0));
        assert!(!point_in_any_rect(490.0, 60.0, &rects, 6.0));
        assert!(!point_in_any_rect(640.0, 120.0, &rects, 6.0));
    }

    #[test]
    fn converts_cursor_coordinates_for_macos_mixed_dpi_and_windows() {
        // macOS secondary 1x monitor at logical x=1512, primary is 2x Retina.
        // Cursor at global logical (1612, 80) -> cursor_phys = (3224, 160), win_phys = (1512, 0).
        let (lx, ly) = cursor_to_window_local(3224.0, 160.0, 1512.0, 0.0, 1.0, 2.0, true);
        assert!((lx - 100.0).abs() < 0.001);
        assert!((ly - 80.0).abs() < 0.001);

        // Windows 1.5x monitor starting at physical (1920, 0), cursor at physical (2070, 90).
        let (wx, wy) = cursor_to_window_local(2070.0, 90.0, 1920.0, 0.0, 1.5, 1.0, false);
        assert!((wx - 100.0).abs() < 0.001);
        assert!((wy - 60.0).abs() < 0.001);
    }
}
