//! Cross-platform OS Dock / Taskbar unread badge aggregation (`desktop.badge`).
//!
//! Tracks independent per-source unread counts (e.g. per Workspace plugin) and reflects the
//! combined total onto the native OS Dock badge (macOS / Linux) or taskbar overlay icon (Windows).

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use tracing::warn;

use crate::error::{DesktopError, DesktopResult};

/// Upper bound for a single source's badge count and the aggregated total.
const MAX_BADGE_COUNT: u32 = 99_999;

/// Manages per-source unread counts and updates the OS application badge.
#[derive(Debug, Default)]
pub struct BadgeHost {
    counts: Mutex<HashMap<String, u32>>,
}

impl BadgeHost {
    /// Creates a new empty `BadgeHost`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Dispatches a `"desktop.badge"` plugin RPC call.
    pub fn handle_call(
        &self,
        app: &AppHandle,
        method: &str,
        input: &Value,
    ) -> DesktopResult<Value> {
        match method {
            "set" => {
                let source = input
                    .get("source")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.len() <= 128)
                    .unwrap_or("default")
                    .to_owned();
                let count = match input.get("count") {
                    None | Some(Value::Null) => 0,
                    Some(Value::Number(num)) => {
                        let raw = num.as_u64().unwrap_or(0);
                        u32::try_from(raw.min(u64::from(MAX_BADGE_COUNT)))
                            .unwrap_or(MAX_BADGE_COUNT)
                    }
                    Some(_) => {
                        return Err(DesktopError::InvalidArgument(
                            "`count` must be a non-negative integer or null".into(),
                        ));
                    }
                };
                let total = self.set_source_count(&source, count)?;
                apply_os_badge(app, total);
                Ok(json!({ "total": total }))
            }
            "get" => {
                let (total, sources) = self.snapshot()?;
                Ok(json!({ "total": total, "sources": sources }))
            }
            "clear" => {
                let source = input
                    .get("source")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let total = match source {
                    Some(name) => self.set_source_count(name, 0)?,
                    None => self.clear_all()?,
                };
                apply_os_badge(app, total);
                Ok(json!({ "total": total }))
            }
            other => Err(DesktopError::Plugin {
                code: "unknown_method".into(),
                message: format!("unknown desktop.badge method `{other}`"),
            }),
        }
    }

    /// Updates one source's unread count and returns the clamped global total.
    pub(crate) fn set_source_count(&self, source: &str, count: u32) -> DesktopResult<u32> {
        let mut guard = self
            .counts
            .lock()
            .map_err(|_| DesktopError::Sidecar("badge mutex poisoned".into()))?;
        if count == 0 {
            guard.remove(source);
        } else {
            guard.insert(source.to_owned(), count.min(MAX_BADGE_COUNT));
        }
        Ok(sum_counts(&guard))
    }

    /// Clears all badge counts and returns 0.
    pub(crate) fn clear_all(&self) -> DesktopResult<u32> {
        let mut guard = self
            .counts
            .lock()
            .map_err(|_| DesktopError::Sidecar("badge mutex poisoned".into()))?;
        guard.clear();
        Ok(0)
    }

    fn snapshot(&self) -> DesktopResult<(u32, HashMap<String, u32>)> {
        let guard = self
            .counts
            .lock()
            .map_err(|_| DesktopError::Sidecar("badge mutex poisoned".into()))?;
        Ok((sum_counts(&guard), guard.clone()))
    }
}

fn sum_counts(counts: &HashMap<String, u32>) -> u32 {
    counts
        .values()
        .copied()
        .fold(0u32, u32::saturating_add)
        .min(MAX_BADGE_COUNT)
}

fn apply_os_badge(app: &AppHandle, total: u32) {
    #[cfg(not(target_os = "windows"))]
    {
        let badge = if total > 0 {
            Some(i64::from(total))
        } else {
            None
        };
        if let Some(win) = app.get_window("main-window") {
            if let Err(err) = win.set_badge_count(badge) {
                warn!("failed setting OS badge count on main-window: {err}");
            }
            return;
        }
        if let Some(win) = app.get_webview_window("main")
            && let Err(err) = win.set_badge_count(badge)
        {
            warn!("failed setting OS badge count on main webview: {err}");
        }
    }

    #[cfg(target_os = "windows")]
    {
        let overlay = if total > 0 {
            let rgba = render_windows_badge_rgba(total);
            Some(tauri::image::Image::new_owned(rgba, 16, 16))
        } else {
            None
        };
        if let Some(win) = app.get_window("main-window") {
            if let Err(err) = win.set_overlay_icon(overlay) {
                warn!("failed setting Windows taskbar overlay badge: {err}");
            }
            return;
        }
        if let Some(win) = app.get_webview_window("main")
            && let Err(err) = win.set_overlay_icon(overlay)
        {
            warn!("failed setting Windows taskbar overlay badge: {err}");
        }
    }
}

/// Renders a crisp 16×16 RGBA notification dot badge for the Windows taskbar overlay icon.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn render_windows_badge_rgba(total: u32) -> Vec<u8> {
    let mut buf = vec![0u8; 16 * 16 * 4];
    let center = 7.5_f32;
    let outer_r2 = 7.2_f32 * 7.2_f32;
    let inner_r2 = 5.6_f32 * 5.6_f32;
    let dot_r2 = if total > 9 {
        2.4_f32 * 2.4_f32
    } else {
        1.8_f32 * 1.8_f32
    };

    for y in 0u8..16 {
        for x in 0u8..16 {
            let dx = f32::from(x) - center;
            let dy = f32::from(y) - center;
            let dist2 = dx * dx + dy * dy;
            let idx = (usize::from(y) * 16 + usize::from(x)) * 4;
            if dist2 <= dot_r2 {
                // Crisp white inner indicator.
                buf[idx] = 255;
                buf[idx + 1] = 255;
                buf[idx + 2] = 255;
                buf[idx + 3] = 255;
            } else if dist2 <= inner_r2 {
                // Saturated crimson pill fill (#ef4444).
                buf[idx] = 239;
                buf[idx + 1] = 68;
                buf[idx + 2] = 68;
                buf[idx + 3] = 255;
            } else if dist2 <= outer_r2 {
                // Subtle dark rim for legibility on light & dark taskbars.
                buf[idx] = 24;
                buf[idx + 1] = 24;
                buf[idx + 2] = 27;
                buf[idx + 3] = 220;
            }
        }
    }
    buf
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn aggregates_and_clears_per_source_badge_counts() {
        let host = BadgeHost::new();
        assert_eq!(host.set_source_count("pigu-chat", 3).unwrap(), 3);
        assert_eq!(host.set_source_count("pigu-meet", 2).unwrap(), 5);
        assert_eq!(host.set_source_count("pigu-chat", 0).unwrap(), 2);
        assert_eq!(host.clear_all().unwrap(), 0);
    }

    #[test]
    fn windows_badge_rgba_renders_non_empty_16x16_icon() {
        let rgba = render_windows_badge_rgba(4);
        assert_eq!(rgba.len(), 16 * 16 * 4);
        let opaque_pixels = rgba.chunks_exact(4).filter(|px| px[3] > 0).count();
        assert!(opaque_pixels > 100);
    }
}
