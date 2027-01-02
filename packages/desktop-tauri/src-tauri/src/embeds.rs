//! Native child `WebView` embed manager built on Tauri v2's `Window::add_child` API.
//!
//! Mirrors Electron's `WebContentsView` embed host (`packages/desktop/src/main/plugin/embeds.ts`),
//! positioning native child webviews at exact CSS-DIP coordinates supplied by the renderer via
//! `PluginEmbed`.

use std::collections::HashMap;
use std::sync::Mutex;

use serde::Deserialize;
use tauri::webview::{NewWindowFeatures, NewWindowResponse, PageLoadPayload};
use tauri::window::Color;
use tauri::{
    AppHandle, LogicalPosition, LogicalSize, Manager, Rect, Webview, WebviewBuilder, WebviewUrl,
};
use tracing::{debug, warn};
use uuid::Uuid;

use crate::error::{DesktopError, DesktopResult};

/// Layout bounds in logical window pixels sent by the renderer's `PluginEmbed` RPC.
#[derive(Debug, Clone, Deserialize)]
pub struct EmbedBounds {
    /// Distance from the left edge of the host window content area.
    pub x: f64,
    /// Distance from the top edge of the host window content area.
    pub y: f64,
    /// Width of the embedded panel.
    pub width: f64,
    /// Height of the embedded panel.
    pub height: f64,
}

/// Complete layout payload sent by `PluginEmbed`.
#[derive(Debug, Clone, Deserialize)]
pub struct EmbedLayout {
    /// Whether the panel slot is visible in the renderer DOM.
    pub visible: bool,
    /// Measured slot bounds, if visible.
    pub bounds: Option<EmbedBounds>,
}

pub(crate) type PageLoadHandler = Box<dyn Fn(Webview, PageLoadPayload<'_>) + Send + Sync + 'static>;
pub(crate) type NavigationHandler = Box<dyn Fn(&url::Url) -> bool + Send + 'static>;
pub(crate) type NewWindowHandler =
    Box<dyn Fn(url::Url, NewWindowFeatures) -> NewWindowResponse<tauri::Wry> + Send + 'static>;

/// Optional callbacks and appearance configuration for creating a native child webview.
#[derive(Default)]
pub(crate) struct EmbedOptions {
    pub(crate) background_color: Option<Color>,
    pub(crate) on_page_load: Option<PageLoadHandler>,
    pub(crate) on_navigation: Option<NavigationHandler>,
    pub(crate) on_new_window: Option<NewWindowHandler>,
}

struct EmbedEntry {
    webview_label: String,
    layout: Option<EmbedLayout>,
    shown: bool,
}

/// Tracks and updates native child webviews hosted inside the main Tauri window.
pub struct EmbedManager {
    entries: Mutex<HashMap<String, EmbedEntry>>,
}

impl EmbedManager {
    /// Creates an empty embed manager.
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn lock(&self) -> DesktopResult<std::sync::MutexGuard<'_, HashMap<String, EmbedEntry>>> {
        self.entries
            .lock()
            .map_err(|_| DesktopError::Sidecar("embed manager mutex poisoned".into()))
    }

    /// Creates a new hidden native child webview inside `main-window` pointing at `url`.
    pub(crate) fn create_with_options(
        &self,
        app: &AppHandle,
        url: &str,
        options: EmbedOptions,
    ) -> DesktopResult<String> {
        let parsed = url::Url::parse(url)
            .map_err(|err| DesktopError::InvalidArgument(format!("invalid embed url: {err}")))?;

        let window = app.get_window("main-window").ok_or_else(|| {
            DesktopError::Sidecar("main-window not found when creating child webview".into())
        })?;

        let embed_id = Uuid::new_v4().to_string();
        let webview_label = format!("embed-{}", &embed_id[..12]);

        let mut builder = WebviewBuilder::new(&webview_label, WebviewUrl::External(parsed));
        if let Some(color) = options.background_color {
            builder = builder.background_color(color);
        }
        if let Some(handler) = options.on_page_load {
            builder = builder.on_page_load(handler);
        }
        if let Some(handler) = options.on_navigation {
            builder = builder.on_navigation(handler);
        }
        if let Some(handler) = options.on_new_window {
            builder = builder.on_new_window(handler);
        }

        let webview = window.add_child(
            builder,
            LogicalPosition::new(0.0, 0.0),
            LogicalSize::new(1.0, 1.0),
        )?;
        let _ = webview.hide();

        debug!(embed_id = %embed_id, label = %webview_label, url = %url, "created native child webview");

        let mut entries = self.lock()?;
        entries.insert(
            embed_id.clone(),
            EmbedEntry {
                webview_label,
                layout: None,
                shown: false,
            },
        );
        Ok(embed_id)
    }

    /// Updates the layout geometry and visibility of an existing embed.
    pub fn set_layout(
        &self,
        app: &AppHandle,
        embed_id: &str,
        layout: Option<EmbedLayout>,
    ) -> DesktopResult<()> {
        let (label, effective_bounds, visible) = {
            let mut entries = self.lock()?;
            let Some(entry) = entries.get_mut(embed_id) else {
                return Ok(());
            };
            entry.layout = layout;
            compute_effective_state(entry)
        };

        apply_webview_state(app, &label, effective_bounds, visible)
    }

    /// Marks whether the plugin itself wants this embed displayed once laid out.
    pub fn set_shown(&self, app: &AppHandle, embed_id: &str, shown: bool) -> DesktopResult<()> {
        let (label, effective_bounds, visible) = {
            let mut entries = self.lock()?;
            let Some(entry) = entries.get_mut(embed_id) else {
                return Ok(());
            };
            entry.shown = shown;
            compute_effective_state(entry)
        };

        apply_webview_state(app, &label, effective_bounds, visible)
    }

    /// Navigates an existing child webview to a new URL.
    pub fn navigate(&self, app: &AppHandle, embed_id: &str, url: &str) -> DesktopResult<()> {
        let parsed = url::Url::parse(url)
            .map_err(|err| DesktopError::InvalidArgument(format!("invalid navigate url: {err}")))?;
        let label = {
            let entries = self.lock()?;
            entries.get(embed_id).map(|e| e.webview_label.clone())
        };
        if let Some(label) = label
            && let Some(webview) = app.get_webview(&label)
        {
            webview.navigate(parsed)?;
        }
        Ok(())
    }

    /// Evaluates JavaScript inside the child webview (e.g. for focus/actions/resize).
    pub fn eval(&self, app: &AppHandle, embed_id: &str, script: &str) -> DesktopResult<()> {
        let label = {
            let entries = self.lock()?;
            entries.get(embed_id).map(|e| e.webview_label.clone())
        };
        if let Some(label) = label
            && let Some(webview) = app.get_webview(&label)
        {
            webview.eval(script)?;
        }
        Ok(())
    }

    /// Focuses the child webview.
    pub fn focus(&self, app: &AppHandle, embed_id: &str) -> DesktopResult<()> {
        let label = {
            let entries = self.lock()?;
            entries.get(embed_id).map(|e| e.webview_label.clone())
        };
        if let Some(label) = label
            && let Some(webview) = app.get_webview(&label)
        {
            webview.set_focus()?;
        }
        Ok(())
    }

    /// Destroys and removes a child webview.
    pub fn destroy(&self, app: &AppHandle, embed_id: &str) -> DesktopResult<()> {
        let label = {
            let mut entries = self.lock()?;
            entries.remove(embed_id).map(|e| e.webview_label)
        };
        if let Some(label) = label
            && let Some(webview) = app.get_webview(&label)
        {
            let _ = webview.hide();
            if let Err(err) = webview.close() {
                warn!(label = %label, "failed closing child webview: {err}");
            }
        }
        Ok(())
    }

    /// Destroys and removes all active child webviews (used on main-window reload/bootstrap).
    pub fn destroy_all(&self, app: &AppHandle) {
        let labels: Vec<String> = {
            let Ok(mut entries) = self.lock() else {
                return;
            };
            entries
                .drain()
                .map(|(_, entry)| entry.webview_label)
                .collect()
        };
        for label in labels {
            if let Some(webview) = app.get_webview(&label) {
                let _ = webview.hide();
                if let Err(err) = webview.close() {
                    warn!(label = %label, "failed closing child webview during reset: {err}");
                }
            }
        }
    }
}

impl Default for EmbedManager {
    fn default() -> Self {
        Self::new()
    }
}

fn compute_effective_state(entry: &EmbedEntry) -> (String, Option<EmbedBounds>, bool) {
    let Some(layout) = &entry.layout else {
        return (entry.webview_label.clone(), None, false);
    };
    let placed = layout.visible
        && layout
            .bounds
            .as_ref()
            .is_some_and(|b| b.width > 0.0 && b.height > 0.0);
    let visible = placed && entry.shown;
    (entry.webview_label.clone(), layout.bounds.clone(), visible)
}

fn apply_webview_state(
    app: &AppHandle,
    label: &str,
    bounds: Option<EmbedBounds>,
    visible: bool,
) -> DesktopResult<()> {
    let Some(webview) = app.get_webview(label) else {
        return Ok(());
    };

    if let Some(b) = bounds
        && b.width > 0.0
        && b.height > 0.0
    {
        let rect = Rect {
            position: LogicalPosition::new(b.x.round(), b.y.round()).into(),
            size: LogicalSize::new(b.width.round(), b.height.round()).into(),
        };
        webview.set_bounds(rect)?;
    }

    if visible {
        webview.show()?;
    } else {
        webview.hide()?;
    }

    Ok(())
}
