//! Generic secure-origin (`http://127.0.0.1`) native child `WebView` media surface manager.
//!
//! On macOS, `WKWebView` does not expose `navigator.mediaDevices.getUserMedia` (camera + hardware
//! `VoiceProcessingIO` acoustic echo cancellation) on custom `tauri://localhost` origins, whereas
//! `http://127.0.0.1` IS treated as a trustworthy secure context and `wry` automatically grants
//! media capture permission. This module lets plugins mount isolated `http://127.0.0.1` child
//! webviews (visible or 1x1 hidden) that communicate cleanly with the main plugin via `NativeHub`
//! `WebSockets` without exposing any Tauri IPC globals.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::AppHandle;
use tracing::info;
use uuid::Uuid;

use crate::audio::AudioRecorder;
use crate::embeds::{EmbedLayout, EmbedManager, EmbedOptions};
use crate::error::{DesktopError, DesktopResult};
use crate::native_hub::{BridgeKind, NativeHub};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenSurfaceRequest {
    #[serde(default)]
    html: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    layout: Option<EmbedLayout>,
    #[serde(default)]
    shown: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetSurfaceLayoutRequest {
    id: String,
    #[serde(default)]
    layout: Option<EmbedLayout>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetSurfaceShownRequest {
    id: String,
    shown: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendSurfaceRequest {
    id: String,
    payload: Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CloseSurfaceRequest {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartAudioOutputRequest {
    #[serde(default)]
    device_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PushAudioOutputRequest {
    pcm16_base64: String,
}

struct ActiveSurface {
    embed_id: String,
    has_bridge: bool,
}

/// Manages secure-origin child `WebView` surfaces on behalf of desktop plugins.
pub struct MediaHost {
    hub: Arc<NativeHub>,
    surfaces: Mutex<HashMap<String, ActiveSurface>>,
}

impl MediaHost {
    /// Creates an idle media surface host backed by the shared [`NativeHub`].
    #[must_use]
    pub fn new(hub: Arc<NativeHub>) -> Self {
        Self {
            hub,
            surfaces: Mutex::new(HashMap::new()),
        }
    }

    /// Dispatches `PluginCall` methods under `ipc = "desktop.media"`.
    pub(crate) async fn handle_call(
        &self,
        app: &AppHandle,
        embeds: &EmbedManager,
        audio: &Arc<AudioRecorder>,
        method: &str,
        input: Value,
    ) -> DesktopResult<Value> {
        match method {
            "capabilities" => Ok(media_capabilities_json()),
            "listAudioDevices" => {
                let recorder = Arc::clone(audio);
                let list = tokio::task::spawn_blocking(move || recorder.list_audio_devices())
                    .await
                    .map_err(|err| {
                        DesktopError::Sidecar(format!("listAudioDevices task failed: {err}"))
                    })?;
                Ok(serde_json::to_value(list)?)
            }
            "startAudioOutput" => {
                let req: StartAudioOutputRequest = if input.is_null() {
                    StartAudioOutputRequest { device_id: None }
                } else {
                    serde_json::from_value(input)?
                };
                let recorder = Arc::clone(audio);
                let info =
                    tokio::task::spawn_blocking(move || recorder.start_output(req.device_id))
                        .await
                        .map_err(|err| {
                            DesktopError::Sidecar(format!("startAudioOutput task failed: {err}"))
                        })??;
                Ok(serde_json::to_value(info)?)
            }
            "pushAudioOutput" => {
                let req: PushAudioOutputRequest = serde_json::from_value(input)?;
                audio.push_output_pcm(&req.pcm16_base64)?;
                Ok(Value::Null)
            }
            "stopAudioOutput" => {
                let recorder = Arc::clone(audio);
                let _ = tokio::task::spawn_blocking(move || recorder.stop_output()).await;
                Ok(Value::Null)
            }
            "openSurface" => {
                let req: OpenSurfaceRequest = serde_json::from_value(input)?;
                self.open_surface(app, embeds, req).await
            }
            "setLayout" => {
                let req: SetSurfaceLayoutRequest = serde_json::from_value(input)?;
                self.set_layout(app, embeds, &req.id, req.layout)?;
                Ok(Value::Null)
            }
            "setShown" => {
                let req: SetSurfaceShownRequest = serde_json::from_value(input)?;
                self.set_shown(app, embeds, &req.id, req.shown)?;
                Ok(Value::Null)
            }
            "send" => {
                let req: SendSurfaceRequest = serde_json::from_value(input)?;
                let delivered = self.hub.send_bridge_message(&req.id, &req.payload)?;
                Ok(json!({ "delivered": delivered }))
            }
            "close" => {
                let req: CloseSurfaceRequest = serde_json::from_value(input)?;
                self.close_surface(app, embeds, &req.id);
                Ok(Value::Null)
            }
            "closeAll" => {
                self.shutdown(app, embeds);
                Ok(Value::Null)
            }
            other => Err(DesktopError::Plugin {
                code: "method".into(),
                message: format!("unknown desktop.media method `{other}`"),
            }),
        }
    }

    async fn open_surface(
        &self,
        app: &AppHandle,
        embeds: &EmbedManager,
        req: OpenSurfaceRequest,
    ) -> DesktopResult<Value> {
        let id = Uuid::new_v4().to_string();

        let (target_url, origin, ws_url, has_bridge) = if let Some(html) = req.html {
            let registered = self
                .hub
                .register_bridge(app.clone(), &id, BridgeKind::Surface, &html, None)
                .await?;
            (
                registered.http_url,
                registered.origin,
                Some(registered.ws_url),
                true,
            )
        } else if let Some(raw_url) = req.url {
            let validated = validate_surface_url(&raw_url)?;
            let origin = validated.origin().ascii_serialization();
            (validated.into(), origin, None, false)
        } else {
            return Err(DesktopError::InvalidArgument(
                "openSurface requires either `html` or `url`".into(),
            ));
        };

        let embed_id = match embeds.create_with_options(app, &target_url, EmbedOptions::default()) {
            Ok(eid) => eid,
            Err(err) => {
                if has_bridge {
                    self.hub.unregister_bridge(&id);
                }
                return Err(err);
            }
        };

        if let Some(layout) = req.layout {
            let _ = embeds.set_layout(app, &embed_id, Some(layout));
        }
        if let Some(shown) = req.shown {
            let _ = embeds.set_shown(app, &embed_id, shown);
        }

        {
            let mut guard = self
                .surfaces
                .lock()
                .map_err(|_| DesktopError::Sidecar("media surface registry poisoned".into()))?;
            guard.insert(
                id.clone(),
                ActiveSurface {
                    embed_id: embed_id.clone(),
                    has_bridge,
                },
            );
        }

        info!(id = %id, embed_id = %embed_id, origin = %origin, "opened secure-origin media surface");

        Ok(json!({
            "id": id,
            "embedId": embed_id,
            "origin": origin,
            "wsUrl": ws_url,
        }))
    }

    fn set_layout(
        &self,
        app: &AppHandle,
        embeds: &EmbedManager,
        id: &str,
        layout: Option<EmbedLayout>,
    ) -> DesktopResult<()> {
        let embed_id = {
            let guard = self
                .surfaces
                .lock()
                .map_err(|_| DesktopError::Sidecar("media surface registry poisoned".into()))?;
            guard.get(id).map(|entry| entry.embed_id.clone())
        };
        if let Some(embed_id) = embed_id {
            embeds.set_layout(app, &embed_id, layout)?;
        }
        Ok(())
    }

    fn set_shown(
        &self,
        app: &AppHandle,
        embeds: &EmbedManager,
        id: &str,
        shown: bool,
    ) -> DesktopResult<()> {
        let embed_id = {
            let guard = self
                .surfaces
                .lock()
                .map_err(|_| DesktopError::Sidecar("media surface registry poisoned".into()))?;
            guard.get(id).map(|entry| entry.embed_id.clone())
        };
        if let Some(embed_id) = embed_id {
            embeds.set_shown(app, &embed_id, shown)?;
        }
        Ok(())
    }

    fn close_surface(&self, app: &AppHandle, embeds: &EmbedManager, id: &str) {
        let removed = self
            .surfaces
            .lock()
            .ok()
            .and_then(|mut guard| guard.remove(id));
        if let Some(entry) = removed {
            if entry.has_bridge {
                self.hub.unregister_bridge(id);
            }
            let _ = embeds.destroy(app, &entry.embed_id);
        }
    }

    /// Destroys all active media surfaces cleanly before application exit.
    pub fn shutdown(&self, app: &AppHandle, embeds: &EmbedManager) {
        let ids: Vec<String> = self
            .surfaces
            .lock()
            .map(|guard| guard.keys().cloned().collect())
            .unwrap_or_default();
        for id in ids {
            self.close_surface(app, embeds, &id);
        }
    }
}

fn validate_surface_url(raw: &str) -> DesktopResult<url::Url> {
    let parsed = url::Url::parse(raw)
        .map_err(|err| DesktopError::InvalidArgument(format!("invalid surface url: {err}")))?;
    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" => {
            let is_loopback = parsed
                .host_str()
                .is_some_and(|h| h == "127.0.0.1" || h == "localhost" || h == "::1");
            if is_loopback {
                Ok(parsed)
            } else {
                Err(DesktopError::InvalidArgument(
                    "http media surface URLs must target 127.0.0.1 or localhost".into(),
                ))
            }
        }
        other => Err(DesktopError::InvalidArgument(format!(
            "unsupported media surface URL scheme `{other}` (use https or loopback http)"
        ))),
    }
}

fn media_capabilities_json() -> Value {
    let os = if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    };
    json!({
        "os": os,
        "nativeGetUserMedia": cfg!(not(target_os = "macos")),
        "nativeGetDisplayMedia": cfg!(not(target_os = "macos")),
        "nativeMicBridge": true,
        "nativeScreenCapture": cfg!(any(target_os = "macos", target_os = "windows")),
        "nativeOverlay": true,
        "secureMediaSurface": true,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn validates_only_https_or_loopback_http_surface_urls() {
        assert!(validate_surface_url("https://pigutoken.com/meet").is_ok());
        assert!(validate_surface_url("http://127.0.0.1:4123/surface").is_ok());
        assert!(validate_surface_url("http://localhost:3000/").is_ok());
        assert!(validate_surface_url("http://example.com/").is_err());
        assert!(validate_surface_url("file:///etc/passwd").is_err());
        assert!(validate_surface_url("javascript:alert(1)").is_err());
    }
}
