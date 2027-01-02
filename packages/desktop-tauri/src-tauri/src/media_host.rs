//! Generic secure-origin (`http://127.0.0.1`) native child `WebView` media surface manager.
//!
//! On macOS, `WKWebView` does not expose `navigator.mediaDevices.getUserMedia` (camera + hardware
//! `VoiceProcessingIO` acoustic echo cancellation) on custom `tauri://localhost` origins, whereas
//! `http://127.0.0.1` IS treated as a trustworthy secure context and `wry` automatically grants
//! media capture permission. This module lets plugins mount isolated `http://127.0.0.1` child
//! webviews (visible or 1x1 hidden) that communicate cleanly with the main plugin via `NativeHub`
//! `WebSockets` without exposing any Tauri IPC globals.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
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

/// Serializable OS video capture (camera) device descriptor exposed via
/// `desktop.media.listVideoDevices`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VideoDeviceInfo {
    /// Stable OS hardware device identifier (queried read-only without opening a stream).
    pub(crate) id: String,
    /// Human-readable OS camera name (e.g. `FaceTime HD Camera` or `MacBook Air的相机`).
    pub(crate) label: String,
    /// Whether this device is the primary/default camera in the OS list.
    pub(crate) is_default: bool,
}

/// Snapshot of currently available OS video capture (camera) devices.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VideoDeviceList {
    /// Available camera devices queried silently without triggering hardware capture LEDs.
    pub(crate) devices: Vec<VideoDeviceInfo>,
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
            "listVideoDevices" => {
                let list = tokio::task::spawn_blocking(list_video_devices)
                    .await
                    .map_err(|err| {
                        DesktopError::Sidecar(format!("listVideoDevices task failed: {err}"))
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

/// Enumerates OS video capture devices read-only without opening any camera stream or triggering
/// hardware indicator LEDs.
#[must_use]
pub(crate) fn list_video_devices() -> VideoDeviceList {
    VideoDeviceList {
        devices: list_platform_video_devices(),
    }
}

fn build_video_device_infos(raw_items: Vec<(String, String)>) -> Vec<VideoDeviceInfo> {
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(raw_items.len());

    for (raw_id, raw_label) in raw_items {
        let label = raw_label.trim();
        if label.is_empty() {
            continue;
        }
        let base_id = {
            let trimmed = raw_id.trim();
            if trimmed.is_empty() { label } else { trimmed }
        };
        let mut id = base_id.to_owned();
        if !seen_ids.insert(id.clone()) {
            let mut suffix = 2usize;
            while !seen_ids.insert(format!("{base_id}#{suffix}")) {
                suffix += 1;
            }
            id = format!("{base_id}#{suffix}");
        }
        let is_default = out.is_empty();
        out.push(VideoDeviceInfo {
            id,
            label: label.to_owned(),
            is_default,
        });
    }
    out
}

#[cfg(any(target_os = "macos", test))]
fn parse_macos_camera_profiler_json(raw: &str) -> Vec<VideoDeviceInfo> {
    let Ok(parsed) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let Some(entries) = parsed.get("SPCameraDataType").and_then(Value::as_array) else {
        return Vec::new();
    };
    let items = entries
        .iter()
        .filter_map(|entry| {
            let label = entry
                .get("_name")
                .and_then(Value::as_str)
                .or_else(|| entry.get("spcamera_model-id").and_then(Value::as_str))?
                .trim();
            if label.is_empty() {
                return None;
            }
            let id = entry
                .get("spcamera_unique-id")
                .and_then(Value::as_str)
                .or_else(|| entry.get("spcamera_model-id").and_then(Value::as_str))
                .unwrap_or(label)
                .trim();
            Some((id.to_owned(), label.to_owned()))
        })
        .collect();
    build_video_device_infos(items)
}

#[cfg(any(target_os = "windows", test))]
fn parse_windows_camera_pnp_json(raw: &str) -> Vec<VideoDeviceInfo> {
    let trimmed = raw.trim().trim_start_matches('\u{feff}');
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Ok(parsed) = serde_json::from_str::<Value>(trimmed) else {
        return Vec::new();
    };
    let entries: Vec<&Value> = match &parsed {
        Value::Array(arr) => arr.iter().collect(),
        Value::Object(_) => vec![&parsed],
        _ => Vec::new(),
    };
    let items = entries
        .into_iter()
        .filter_map(|entry| {
            let label = entry
                .get("Name")
                .or_else(|| entry.get("FriendlyName"))
                .and_then(Value::as_str)?
                .trim();
            if label.is_empty() {
                return None;
            }
            let id = entry
                .get("DeviceID")
                .or_else(|| entry.get("InstanceId"))
                .and_then(Value::as_str)
                .unwrap_or(label)
                .trim();
            Some((id.to_owned(), label.to_owned()))
        })
        .collect();
    build_video_device_infos(items)
}

#[cfg(any(target_os = "linux", test))]
fn parse_linux_v4l2_entries(
    raw_entries: Vec<(String, Option<String>, String)>,
) -> Vec<VideoDeviceInfo> {
    let mut numbered: Vec<(u32, String, String)> = raw_entries
        .into_iter()
        .filter_map(|(node, index_text, label)| {
            let suffix = node.strip_prefix("video")?;
            let num = suffix.parse::<u32>().ok()?;
            // V4L2 exposes dual nodes per UVC device: index 0 is video capture, index 1+ is metadata.
            if let Some(idx) = index_text.as_deref().map(str::trim)
                && !idx.is_empty()
                && idx != "0"
            {
                return None;
            }
            let clean_label = label.trim();
            if clean_label.is_empty() {
                return None;
            }
            Some((num, format!("/dev/{node}"), clean_label.to_owned()))
        })
        .collect();
    numbered.sort_by_key(|(num, _, _)| *num);
    let items = numbered
        .into_iter()
        .map(|(_, dev_path, label)| (dev_path, label))
        .collect();
    build_video_device_infos(items)
}

#[cfg(target_os = "macos")]
fn list_platform_video_devices() -> Vec<VideoDeviceInfo> {
    let output = std::process::Command::new("/usr/sbin/system_profiler")
        .args(["SPCameraDataType", "-json"])
        .output();
    let Ok(out) = output else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_macos_camera_profiler_json(&stdout)
}

#[cfg(target_os = "windows")]
fn list_platform_video_devices() -> Vec<VideoDeviceInfo> {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const PS_SCRIPT: &str = concat!(
        "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; ",
        "$d = @(Get-CimInstance Win32_PnPEntity -Filter \"Status='OK' AND (PNPClass='Camera' OR PNPClass='Image')\" ",
        "| Select-Object DeviceID, Name); ",
        "ConvertTo-Json -Compress -InputObject $d"
    );

    let output = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            PS_SCRIPT,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let Ok(out) = output else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_windows_camera_pnp_json(&stdout)
}

#[cfg(target_os = "linux")]
fn list_platform_video_devices() -> Vec<VideoDeviceInfo> {
    let Ok(dir) = std::fs::read_dir("/sys/class/video4linux") else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for entry in dir.flatten() {
        let node = entry.file_name().to_string_lossy().into_owned();
        if !node.starts_with("video") {
            continue;
        }
        let path = entry.path();
        let Ok(label) = std::fs::read_to_string(path.join("name")) else {
            continue;
        };
        let index_text = std::fs::read_to_string(path.join("index")).ok();
        entries.push((node, index_text, label));
    }
    parse_linux_v4l2_entries(entries)
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn list_platform_video_devices() -> Vec<VideoDeviceInfo> {
    Vec::new()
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

    #[test]
    fn parses_macos_camera_profiler_json_cleanly() {
        let raw = r#"{
          "SPCameraDataType": [
            {
              "_name": "MacBook Air的相机",
              "spcamera_model-id": "MacBook Air的相机",
              "spcamera_unique-id": "6C707041-05AC-0010-000C-000000000001"
            },
            {
              "_name": "Logitech C920",
              "spcamera_unique-id": "USB-046D-082D"
            },
            {
              "_name": "Logitech C920",
              "spcamera_unique-id": "USB-046D-082D"
            }
          ]
        }"#;
        let devices = parse_macos_camera_profiler_json(raw);
        assert_eq!(devices.len(), 3);
        assert_eq!(
            devices[0],
            VideoDeviceInfo {
                id: "6C707041-05AC-0010-000C-000000000001".into(),
                label: "MacBook Air的相机".into(),
                is_default: true,
            }
        );
        assert_eq!(devices[1].id, "USB-046D-082D");
        assert!(!devices[1].is_default);
        assert_eq!(devices[2].id, "USB-046D-082D#2");
    }

    #[test]
    fn parses_windows_camera_pnp_json_object_array_and_empty() {
        let single = r#"{"DeviceID":"USB\\VID_046D&PID_082D\\123","Name":"罗技高清摄像头"}"#;
        let one = parse_windows_camera_pnp_json(single);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].label, "罗技高清摄像头");
        assert!(one[0].is_default);

        let multi = r#"[{"DeviceID":"CAM-1","Name":"Integrated Camera"},{"DeviceID":"CAM-2","Name":"OBS Virtual Camera"}]"#;
        let two = parse_windows_camera_pnp_json(multi);
        assert_eq!(two.len(), 2);
        assert!(two[0].is_default);
        assert!(!two[1].is_default);

        assert_eq!(parse_windows_camera_pnp_json(""), Vec::new());
        assert_eq!(parse_windows_camera_pnp_json("[]"), Vec::new());
    }

    #[test]
    fn parses_linux_v4l2_entries_skipping_metadata_nodes_and_sorting_numerically() {
        let parsed = parse_linux_v4l2_entries(vec![
            ("video10".into(), Some("0\n".into()), "USB Cam 2\n".into()),
            (
                "video1".into(),
                Some("1\n".into()),
                "Integrated Webcam".into(),
            ),
            (
                "video0".into(),
                Some("0\n".into()),
                "Integrated Webcam\n".into(),
            ),
            ("video2".into(), None, "Virtual Cam".into()),
        ]);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].id, "/dev/video0");
        assert!(parsed[0].is_default);
        assert_eq!(parsed[1].id, "/dev/video2");
        assert_eq!(parsed[2].id, "/dev/video10");
    }
}
