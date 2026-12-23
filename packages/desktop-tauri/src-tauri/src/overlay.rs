//! Generic transparent always-on-top click-through desktop overlay window manager.
//!
//! Enables plugins (such as live screen-annotation layers, focus/spotlight tools, or floating
//! desktop HUDs) to open frameless transparent `WebviewWindow` overlays positioned over any
//! physical display, toggle cursor click-through dynamically, and exchange real-time JSON messages
//! over `NativeHub`'s authenticated loopback WebSocket without exposing Tauri IPC globals.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, WebviewUrl, WebviewWindowBuilder,
    WindowEvent,
};
use tracing::{info, warn};
use uuid::Uuid;

use crate::error::{DesktopError, DesktopResult};
use crate::native_hub::{BridgeKind, NativeHub};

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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenOverlayRequest {
    html: String,
    #[serde(default)]
    display_id: Option<String>,
    #[serde(default)]
    screen_index: Option<usize>,
    #[serde(default)]
    ignore_mouse: Option<bool>,
    #[serde(default)]
    always_on_top: Option<bool>,
    #[serde(default)]
    visible_on_all_workspaces: Option<bool>,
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
struct SetDisplayRequest {
    id: String,
    #[serde(default)]
    display_id: Option<String>,
    #[serde(default)]
    screen_index: Option<usize>,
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

struct ActiveOverlay {
    label: String,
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
            "setDisplay" => {
                let req: SetDisplayRequest = serde_json::from_value(input)?;
                let info = self.move_to_display(
                    app,
                    &req.id,
                    req.display_id.as_deref(),
                    req.screen_index,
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
        let target = select_display(&displays, req.display_id.as_deref(), req.screen_index)
            .ok_or_else(|| {
                DesktopError::Sidecar("no host displays available for overlay".into())
            })?;

        let id = Uuid::new_v4().to_string();
        let label = format!("pigu-overlay-{}", &id[..12]);
        let ignore_mouse = req.ignore_mouse.unwrap_or(true);
        let always_on_top = req.always_on_top.unwrap_or(true);
        let visible_on_all_workspaces = req.visible_on_all_workspaces.unwrap_or(true);
        let title = req
            .title
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map_or_else(|| label.clone(), str::to_owned);

        let registered = self
            .hub
            .register_bridge(
                app.clone(),
                &id,
                BridgeKind::Overlay,
                &req.html,
                Some(label.clone()),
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
                },
            );
        }

        let overlays_cleanup = Arc::clone(&self.overlays);
        let hub_cleanup = Arc::clone(&self.hub);
        let app_cleanup = app.clone();
        let id_cleanup = id.clone();
        window.on_window_event(move |event| {
            if matches!(event, WindowEvent::Destroyed) {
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
        }))
    }

    fn set_ignore_mouse(&self, app: &AppHandle, id: &str, ignore: bool) -> DesktopResult<()> {
        let label = {
            let guard = self
                .overlays
                .lock()
                .map_err(|_| DesktopError::Sidecar("overlay registry mutex poisoned".into()))?;
            guard.get(id).map(|entry| entry.label.clone())
        };
        if let Some(label) = label
            && let Some(win) = app.get_webview_window(&label)
        {
            win.set_ignore_cursor_events(ignore)?;
        }
        Ok(())
    }

    fn move_to_display(
        &self,
        app: &AppHandle,
        id: &str,
        display_id: Option<&str>,
        screen_index: Option<usize>,
    ) -> DesktopResult<DisplayInfo> {
        let displays = enumerate_displays(app)?;
        let target = select_display(&displays, display_id, screen_index)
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
        if let Some(entry) = removed
            && let Some(win) = app.get_webview_window(&entry.label)
        {
            let _ = win.close();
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
) -> Option<DisplayInfo> {
    if let Some(wanted_id) = display_id
        && let Some(found) = displays
            .iter()
            .find(|d| d.id == wanted_id || d.name == wanted_id)
    {
        return Some(found.clone());
    }
    if let Some(idx) = screen_index
        && let Some(found) = displays.get(idx)
    {
        return Some(found.clone());
    }
    displays
        .iter()
        .find(|d| d.is_primary)
        .or_else(|| displays.first())
        .cloned()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn selects_display_by_id_then_index_then_primary() {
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
            select_display(&displays, Some("display:1"), None)
                .unwrap()
                .screen_index,
            1
        );
        assert_eq!(
            select_display(&displays, None, Some(1)).unwrap().name,
            "Studio Display"
        );
        assert_eq!(
            select_display(&displays, Some("missing"), None)
                .unwrap()
                .screen_index,
            0
        );
    }
}
