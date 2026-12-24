//! Cross-platform native screen & window source enumeration and live frame streaming.
//!
//! Powered by `xcap` (macOS `ScreenCaptureKit` + Windows `DXGI`/`GDI`) and `NativeHub`'s
//! authenticated loopback WebSocket, allowing plugins to enumerate displays/windows with real
//! thumbnails and stream live frames into a standard WebRTC `MediaStream` via `<canvas>.captureStream`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use base64::Engine;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{ColorType, DynamicImage, RgbImage, RgbaImage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::error::{DesktopError, DesktopResult};
use crate::native_hub::{CaptureFrame, NativeHub};

const DEFAULT_FPS: u32 = 15;
const MIN_FPS: u32 = 1;
const MAX_FPS: u32 = 30;
const DEFAULT_MAX_WIDTH: u32 = 1600;
const MIN_MAX_WIDTH: u32 = 320;
const MAX_MAX_WIDTH: u32 = 2560;
const DEFAULT_JPEG_QUALITY: u8 = 78;
const DEFAULT_THUMBNAIL_WIDTH: u32 = 320;
const MIN_WINDOW_DIMENSION: u32 = 64;

/// A screen or window capture source returned by `desktop.capture` `listSources`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CaptureSource {
    pub(crate) id: String,
    pub(crate) kind: String,
    pub(crate) name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) app_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) display_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) screen_index: Option<usize>,
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) scale_factor: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) is_primary: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) thumbnail_data_url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListSourcesRequest {
    #[serde(default)]
    types: Option<Vec<String>>,
    #[serde(default)]
    thumbnail_width: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartSessionRequest {
    source_id: String,
    #[serde(default)]
    fps: Option<u32>,
    #[serde(default)]
    max_width: Option<u32>,
    #[serde(default)]
    quality: Option<u8>,
    #[serde(default)]
    include_cursor: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StopSessionRequest {
    session_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParsedSourceId {
    Screen(u32),
    Window(u32),
}

struct ActiveCaptureSession {
    stop_flag: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

/// Manages active screen/window capture threads and integrates with [`NativeHub`].
pub struct CaptureHost {
    hub: Arc<NativeHub>,
    sessions: Mutex<HashMap<String, ActiveCaptureSession>>,
}

impl CaptureHost {
    /// Creates an idle capture host backed by the shared [`NativeHub`].
    #[must_use]
    pub fn new(hub: Arc<NativeHub>) -> Self {
        Self {
            hub,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// Dispatches `PluginCall` methods under `ipc = "desktop.capture"`.
    pub(crate) async fn handle_call(&self, method: &str, input: Value) -> DesktopResult<Value> {
        match method {
            "listSources" => {
                let req: ListSourcesRequest = if input.is_null() {
                    ListSourcesRequest {
                        types: None,
                        thumbnail_width: None,
                    }
                } else {
                    serde_json::from_value(input)?
                };
                let sources = tokio::task::spawn_blocking(move || list_sources_blocking(&req))
                    .await
                    .map_err(|err| {
                        DesktopError::Sidecar(format!("listSources join failed: {err}"))
                    })??;
                Ok(serde_json::to_value(sources)?)
            }
            "startSession" => {
                let req: StartSessionRequest = serde_json::from_value(input)?;
                self.start_session(req).await
            }
            "stopSession" => {
                let req: StopSessionRequest = serde_json::from_value(input)?;
                self.stop_session(&req.session_id).await;
                Ok(Value::Null)
            }
            "stopAll" => {
                self.shutdown().await;
                Ok(Value::Null)
            }
            other => Err(DesktopError::Plugin {
                code: "method".into(),
                message: format!("unknown desktop.capture method `{other}`"),
            }),
        }
    }

    async fn start_session(&self, req: StartSessionRequest) -> DesktopResult<Value> {
        let parsed = parse_source_id(&req.source_id)?;
        let fps = req.fps.unwrap_or(DEFAULT_FPS).clamp(MIN_FPS, MAX_FPS);
        let max_width = req
            .max_width
            .unwrap_or(DEFAULT_MAX_WIDTH)
            .clamp(MIN_MAX_WIDTH, MAX_MAX_WIDTH);
        let quality = req.quality.unwrap_or(DEFAULT_JPEG_QUALITY).clamp(30, 95);
        let include_cursor = req.include_cursor.unwrap_or(true);

        let session_id = Uuid::new_v4().to_string();
        let (frame_tx, frame_rx) = watch::channel::<Option<CaptureFrame>>(None);
        let registered = self.hub.register_capture(&session_id, frame_rx).await?;

        let stop_flag = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<DesktopResult<(u32, u32)>>();

        let stop_clone = Arc::clone(&stop_flag);
        let sid_clone = session_id.clone();
        let join = std::thread::Builder::new()
            .name(format!("pigu-capture-{}", &session_id[..8]))
            .spawn(move || {
                run_capture_loop(
                    parsed,
                    fps,
                    max_width,
                    quality,
                    include_cursor,
                    &stop_clone,
                    &frame_tx,
                    ready_tx,
                );
                debug!(session_id = %sid_clone, "screen capture thread exited");
            })
            .map_err(|err| {
                self.hub.unregister_capture(&session_id);
                DesktopError::Sidecar(format!("failed to spawn capture thread: {err}"))
            })?;

        let (width, height) = match tokio::time::timeout(Duration::from_secs(10), ready_rx).await {
            Ok(Ok(Ok(dims))) => dims,
            Ok(Ok(Err(err))) => {
                stop_flag.store(true, Ordering::SeqCst);
                self.hub.unregister_capture(&session_id);
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = join.join();
                })
                .await;
                return Err(err);
            }
            Ok(Err(_)) | Err(_) => {
                stop_flag.store(true, Ordering::SeqCst);
                self.hub.unregister_capture(&session_id);
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = join.join();
                })
                .await;
                return Err(DesktopError::Sidecar(
                    "timed out initializing native screen capture (check Screen Recording permission)"
                        .into(),
                ));
            }
        };

        {
            let mut guard = self
                .sessions
                .lock()
                .map_err(|_| DesktopError::Sidecar("capture sessions mutex poisoned".into()))?;
            guard.insert(
                session_id.clone(),
                ActiveCaptureSession {
                    stop_flag,
                    join: Some(join),
                },
            );
        }

        info!(
            session_id = %session_id,
            source_id = %req.source_id,
            width,
            height,
            fps,
            "native screen capture session started"
        );

        Ok(json!({
            "sessionId": session_id,
            "wsUrl": registered.ws_url,
            "frameUrl": registered.frame_url,
            "sourceId": req.source_id,
            "width": width,
            "height": height,
            "fps": fps,
        }))
    }

    async fn stop_session(&self, session_id: &str) {
        self.hub.unregister_capture(session_id);
        let removed = self
            .sessions
            .lock()
            .ok()
            .and_then(|mut guard| guard.remove(session_id));
        if let Some(mut session) = removed {
            session.stop_flag.store(true, Ordering::SeqCst);
            if let Some(join) = session.join.take() {
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = join.join();
                })
                .await;
            }
            info!(session_id = %session_id, "native screen capture session stopped");
        }
    }

    /// Stops all active capture sessions cleanly during app shutdown.
    pub async fn shutdown(&self) {
        let ids: Vec<String> = self
            .sessions
            .lock()
            .map(|guard| guard.keys().cloned().collect())
            .unwrap_or_default();
        for id in ids {
            self.stop_session(&id).await;
        }
    }
}

fn parse_source_id(raw: &str) -> DesktopResult<ParsedSourceId> {
    if let Some(rest) = raw.strip_prefix("screen:")
        && let Ok(id) = rest.parse::<u32>()
    {
        return Ok(ParsedSourceId::Screen(id));
    }
    if let Some(rest) = raw.strip_prefix("window:")
        && let Ok(id) = rest.parse::<u32>()
    {
        return Ok(ParsedSourceId::Window(id));
    }
    Err(DesktopError::InvalidArgument(format!(
        "invalid capture sourceId `{raw}` (expected `screen:<id>` or `window:<id>`)"
    )))
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn list_sources_blocking(req: &ListSourcesRequest) -> DesktopResult<Vec<CaptureSource>> {
    let want_screens = req
        .types
        .as_ref()
        .is_none_or(|list| list.iter().any(|t| t == "screen"));
    let want_windows = req
        .types
        .as_ref()
        .is_none_or(|list| list.iter().any(|t| t == "window"));
    let thumb_width = req
        .thumbnail_width
        .unwrap_or(DEFAULT_THUMBNAIL_WIDTH)
        .min(640);

    let mut out = Vec::new();

    if want_screens {
        let monitors = xcap::Monitor::all()
            .map_err(|err| DesktopError::Sidecar(format!("failed enumerating displays: {err}")))?;
        for (idx, monitor) in monitors.into_iter().enumerate() {
            let Ok(id) = monitor.id() else {
                continue;
            };
            let name = monitor
                .name()
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("Display {}", idx + 1));
            let x = monitor.x().unwrap_or(0);
            let y = monitor.y().unwrap_or(0);
            let width = monitor.width().unwrap_or(0);
            let height = monitor.height().unwrap_or(0);
            let scale_factor = monitor.scale_factor().unwrap_or(1.0);
            let is_primary = monitor.is_primary().unwrap_or(idx == 0);
            let thumbnail_data_url = if thumb_width > 0 {
                monitor
                    .capture_image()
                    .ok()
                    .and_then(|img| encode_thumbnail_data_url(&img, thumb_width))
            } else {
                None
            };

            out.push(CaptureSource {
                id: format!("screen:{id}"),
                kind: "screen".to_owned(),
                name,
                app_name: None,
                display_id: Some(id.to_string()),
                screen_index: Some(idx),
                x,
                y,
                width,
                height,
                scale_factor,
                is_primary: Some(is_primary),
                thumbnail_data_url,
            });
        }
    }

    if want_windows {
        let windows = xcap::Window::all().unwrap_or_default();
        for win in windows {
            if win.is_minimized().unwrap_or(false) {
                continue;
            }
            let Ok(id) = win.id() else {
                continue;
            };
            let width = win.width().unwrap_or(0);
            let height = win.height().unwrap_or(0);
            if width < MIN_WINDOW_DIMENSION || height < MIN_WINDOW_DIMENSION {
                continue;
            }
            let title = win.title().unwrap_or_default();
            let app_name = win.app_name().unwrap_or_default();
            if title.trim().is_empty() && app_name.trim().is_empty() {
                continue;
            }
            // Skip Pigu's own transparent overlay windows from capture pickers.
            if title.starts_with("pigu-overlay-") {
                continue;
            }
            let display_name = if title.trim().is_empty() {
                app_name.clone()
            } else {
                title
            };
            let x = win.x().unwrap_or(0);
            let y = win.y().unwrap_or(0);
            let scale_factor = win
                .current_monitor()
                .ok()
                .and_then(|m| m.scale_factor().ok())
                .unwrap_or(1.0);
            let thumbnail_data_url = if thumb_width > 0 {
                win.capture_image()
                    .ok()
                    .and_then(|img| encode_thumbnail_data_url(&img, thumb_width))
            } else {
                None
            };

            out.push(CaptureSource {
                id: format!("window:{id}"),
                kind: "window".to_owned(),
                name: display_name,
                app_name: (!app_name.trim().is_empty()).then_some(app_name),
                display_id: None,
                screen_index: None,
                x,
                y,
                width,
                height,
                scale_factor,
                is_primary: None,
                thumbnail_data_url,
            });
        }
    }

    Ok(out)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn list_sources_blocking(_req: &ListSourcesRequest) -> DesktopResult<Vec<CaptureSource>> {
    Ok(Vec::new())
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[allow(clippy::too_many_arguments)]
fn run_capture_loop(
    source: ParsedSourceId,
    fps: u32,
    max_width: u32,
    quality: u8,
    include_cursor: bool,
    stop_flag: &Arc<AtomicBool>,
    frame_tx: &watch::Sender<Option<CaptureFrame>>,
    ready_tx: tokio::sync::oneshot::Sender<DesktopResult<(u32, u32)>>,
) {
    match source {
        ParsedSourceId::Screen(target_id) => run_screen_capture(
            target_id,
            fps,
            max_width,
            quality,
            include_cursor,
            stop_flag,
            frame_tx,
            ready_tx,
        ),
        ParsedSourceId::Window(target_id) => run_window_capture(
            target_id, fps, max_width, quality, stop_flag, frame_tx, ready_tx,
        ),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
#[allow(clippy::too_many_arguments)]
fn run_capture_loop(
    _source: ParsedSourceId,
    _fps: u32,
    _max_width: u32,
    _quality: u8,
    _include_cursor: bool,
    _stop_flag: &Arc<AtomicBool>,
    _frame_tx: &watch::Sender<Option<CaptureFrame>>,
    ready_tx: tokio::sync::oneshot::Sender<DesktopResult<(u32, u32)>>,
) {
    let _ = ready_tx.send(Err(DesktopError::Plugin {
        code: "unavailable".into(),
        message: "native screen capture is currently supported on macOS and Windows".into(),
    }));
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn publish_jpeg_frame(
    frame_tx: &watch::Sender<Option<CaptureFrame>>,
    seq: &mut u64,
    jpeg: Vec<u8>,
) {
    *seq = seq.saturating_add(1);
    let _ = frame_tx.send(Some(CaptureFrame {
        seq: *seq,
        jpeg: Arc::new(jpeg),
    }));
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[allow(clippy::too_many_arguments)]
fn run_screen_capture(
    target_id: u32,
    fps: u32,
    max_width: u32,
    quality: u8,
    include_cursor: bool,
    stop_flag: &Arc<AtomicBool>,
    frame_tx: &watch::Sender<Option<CaptureFrame>>,
    ready_tx: tokio::sync::oneshot::Sender<DesktopResult<(u32, u32)>>,
) {
    let monitors = match xcap::Monitor::all() {
        Ok(list) => list,
        Err(err) => {
            let _ = ready_tx.send(Err(DesktopError::Sidecar(format!(
                "failed enumerating monitors: {err}"
            ))));
            return;
        }
    };
    let Some(monitor) = monitors
        .into_iter()
        .find(|m| m.id().ok() == Some(target_id))
    else {
        let _ = ready_tx.send(Err(DesktopError::InvalidArgument(format!(
            "display `{target_id}` not found"
        ))));
        return;
    };

    let mon_w = monitor.width().unwrap_or(1280).max(1);
    let mon_h = monitor.height().unwrap_or(720).max(1);
    let mut out_dims = compute_scaled_dimensions(mon_w, mon_h, max_width);
    let mut ready_tx = Some(ready_tx);
    let mut frame_seq: u64 = 0;

    // Push one initial snapshot immediately so static displays show content at T=0ms
    // even before ScreenCaptureKit emits its first damage-driven video frame.
    if let Ok(initial_img) = monitor.capture_image() {
        let initial_dims =
            compute_scaled_dimensions(initial_img.width(), initial_img.height(), max_width);
        if initial_dims.0 > 0 && initial_dims.1 > 0 {
            out_dims = initial_dims;
        }
        if let Some(jpeg) = encode_rgba_image_to_jpeg(&initial_img, max_width, quality) {
            publish_jpeg_frame(frame_tx, &mut frame_seq, jpeg);
        }
    }

    let pool = xcap::FrameBufferPool::new(3);
    let options = xcap::VideoRecorderOptions::default()
        .fps(fps)
        .captures_cursor(include_cursor)
        .excludes_own_windows(false)
        .output_size(xcap::OutputSize::Logical)
        .channel_capacity(2)
        .buffer_pool(pool.clone());

    if let Ok((recorder, receiver)) = monitor.video_recorder_with_options(options)
        && recorder.start().is_ok()
    {
        if let Some(tx) = ready_tx.take() {
            let _ = tx.send(Ok(out_dims));
        }
        let started_at = Instant::now();
        let mut received_any_frame = false;
        let mut should_fallback = false;
        while !stop_flag.load(Ordering::Relaxed) {
            match receiver.recv_timeout(Duration::from_millis(100)) {
                Ok(frame) => {
                    if !frame.raw.is_empty()
                        && let Some(jpeg) = encode_rgba_slice_to_jpeg(
                            &frame.raw,
                            frame.width,
                            frame.height,
                            max_width,
                            quality,
                        )
                    {
                        received_any_frame = true;
                        publish_jpeg_frame(frame_tx, &mut frame_seq, jpeg);
                    }
                    pool.recycle(frame.raw);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if !received_any_frame && started_at.elapsed() >= Duration::from_secs(2) {
                        warn!(
                            target_id,
                            "video_recorder delivered no frames within 2s; falling back to periodic monitor capture"
                        );
                        should_fallback = true;
                        break;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    if !stop_flag.load(Ordering::Relaxed) {
                        warn!(
                            target_id,
                            "video_recorder disconnected early; falling back to periodic monitor capture"
                        );
                        should_fallback = true;
                    }
                    break;
                }
            }
        }
        let _ = recorder.stop();
        if !should_fallback || stop_flag.load(Ordering::Relaxed) {
            return;
        }
    } else {
        warn!(
            target_id,
            "video_recorder unavailable; falling back to periodic monitor capture"
        );
    }

    // Fallback to periodic full-monitor screenshots if the native video recorder cannot start
    // or delivers no frames.
    if let Some(tx) = ready_tx.take() {
        let _ = tx.send(Ok(out_dims));
    }
    let interval = Duration::from_millis(u64::from(1000 / fps.max(1)));
    while !stop_flag.load(Ordering::Relaxed) {
        let started = Instant::now();
        if let Ok(img) = monitor.capture_image()
            && let Some(jpeg) = encode_rgba_image_to_jpeg(&img, max_width, quality)
        {
            publish_jpeg_frame(frame_tx, &mut frame_seq, jpeg);
        }
        sleep_remaining(started, interval, stop_flag);
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn run_window_capture(
    target_id: u32,
    fps: u32,
    max_width: u32,
    quality: u8,
    stop_flag: &Arc<AtomicBool>,
    frame_tx: &watch::Sender<Option<CaptureFrame>>,
    ready_tx: tokio::sync::oneshot::Sender<DesktopResult<(u32, u32)>>,
) {
    let windows = match xcap::Window::all() {
        Ok(list) => list,
        Err(err) => {
            let _ = ready_tx.send(Err(DesktopError::Sidecar(format!(
                "failed enumerating windows: {err}"
            ))));
            return;
        }
    };
    let Some(win) = windows.into_iter().find(|w| w.id().ok() == Some(target_id)) else {
        let _ = ready_tx.send(Err(DesktopError::InvalidArgument(format!(
            "window `{target_id}` not found"
        ))));
        return;
    };

    let mut frame_seq: u64 = 0;
    let first_frame = match win.capture_image() {
        Ok(img) => img,
        Err(err) => {
            let _ = ready_tx.send(Err(DesktopError::Sidecar(format!(
                "failed capturing window `{target_id}`: {err}"
            ))));
            return;
        }
    };
    let (out_w, out_h) =
        compute_scaled_dimensions(first_frame.width(), first_frame.height(), max_width);
    if let Some(jpeg) = encode_rgba_image_to_jpeg(&first_frame, max_width, quality) {
        publish_jpeg_frame(frame_tx, &mut frame_seq, jpeg);
    }
    let _ = ready_tx.send(Ok((out_w, out_h)));

    let interval = Duration::from_millis(u64::from(1000 / fps.max(1)));
    while !stop_flag.load(Ordering::Relaxed) {
        let started = Instant::now();
        if let Ok(img) = win.capture_image()
            && let Some(jpeg) = encode_rgba_image_to_jpeg(&img, max_width, quality)
        {
            publish_jpeg_frame(frame_tx, &mut frame_seq, jpeg);
        }
        sleep_remaining(started, interval, stop_flag);
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn sleep_remaining(started: Instant, interval: Duration, stop_flag: &Arc<AtomicBool>) {
    while !stop_flag.load(Ordering::Relaxed) {
        let elapsed = started.elapsed();
        if elapsed >= interval {
            break;
        }
        let step = interval
            .saturating_sub(elapsed)
            .min(Duration::from_millis(25));
        std::thread::sleep(step);
    }
}

fn compute_scaled_dimensions(width: u32, height: u32, max_width: u32) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (0, 0);
    }
    let (raw_w, raw_h) = if width <= max_width {
        (width, height)
    } else {
        let scaled_h = (u64::from(height) * u64::from(max_width) / u64::from(width)).max(2);
        (max_width, u32::try_from(scaled_h).unwrap_or(height))
    };
    // Ensure even dimensions (>= 2) for YUV420 WebRTC/VideoToolbox hardware encoders.
    ((raw_w & !1).max(2), (raw_h & !1).max(2))
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn encode_thumbnail_data_url(image: &RgbaImage, max_width: u32) -> Option<String> {
    let jpeg = encode_rgba_image_to_jpeg(image, max_width, 70)?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(jpeg);
    Some(format!("data:image/jpeg;base64,{encoded}"))
}

fn encode_rgba_slice_to_jpeg(
    raw_rgba: &[u8],
    width: u32,
    height: u32,
    max_width: u32,
    quality: u8,
) -> Option<Vec<u8>> {
    let expected = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(4)?;
    if raw_rgba.len() < expected || width == 0 || height == 0 {
        return None;
    }

    if width <= max_width {
        return encode_rgb_bytes_to_jpeg(
            &rgba_slice_to_rgb(&raw_rgba[..expected]),
            width,
            height,
            quality,
        );
    }

    let img = RgbaImage::from_raw(width, height, raw_rgba[..expected].to_vec())?;
    encode_rgba_image_to_jpeg(&img, max_width, quality)
}

fn encode_rgba_image_to_jpeg(image: &RgbaImage, max_width: u32, quality: u8) -> Option<Vec<u8>> {
    let width = image.width();
    let height = image.height();
    if width == 0 || height == 0 {
        return None;
    }

    let (target_w, target_h) = compute_scaled_dimensions(width, height, max_width);
    if target_w == width && target_h == height {
        let rgb = rgba_slice_to_rgb(image.as_raw());
        return encode_rgb_bytes_to_jpeg(&rgb, width, height, quality);
    }

    let resized: RgbImage = DynamicImage::ImageRgba8(image.clone())
        .resize_exact(target_w, target_h, FilterType::Triangle)
        .to_rgb8();
    encode_rgb_bytes_to_jpeg(resized.as_raw(), target_w, target_h, quality)
}

fn rgba_slice_to_rgb(rgba: &[u8]) -> Vec<u8> {
    let pixel_count = rgba.len() / 4;
    let mut rgb = Vec::with_capacity(pixel_count * 3);
    for px in rgba.chunks_exact(4) {
        rgb.push(px[0]);
        rgb.push(px[1]);
        rgb.push(px[2]);
    }
    rgb
}

fn encode_rgb_bytes_to_jpeg(rgb: &[u8], width: u32, height: u32, quality: u8) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity((rgb.len() / 8).max(4096));
    let mut encoder = JpegEncoder::new_with_quality(&mut out, quality);
    encoder
        .encode(rgb, width, height, ColorType::Rgb8.into())
        .ok()?;
    Some(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn parses_screen_and_window_source_ids() {
        assert_eq!(
            parse_source_id("screen:42").unwrap(),
            ParsedSourceId::Screen(42)
        );
        assert_eq!(
            parse_source_id("window:77").unwrap(),
            ParsedSourceId::Window(77)
        );
        assert!(parse_source_id("monitor:1").is_err());
        assert!(parse_source_id("screen:abc").is_err());
    }

    #[test]
    fn scales_dimensions_preserving_aspect_ratio() {
        assert_eq!(compute_scaled_dimensions(3840, 2160, 1920), (1920, 1080));
        assert_eq!(compute_scaled_dimensions(1280, 720, 1600), (1280, 720));
        assert_eq!(compute_scaled_dimensions(0, 720, 1600), (0, 0));
    }

    #[test]
    fn encodes_rgba_frame_to_valid_jpeg_with_downscale() {
        let mut rgba = vec![0u8; 64 * 32 * 4];
        for px in rgba.chunks_exact_mut(4) {
            px[0] = 64;
            px[1] = 160;
            px[2] = 240;
            px[3] = 255;
        }
        let jpeg = encode_rgba_slice_to_jpeg(&rgba, 64, 32, 32, 80).unwrap();
        // JPEG SOI marker is 0xFF 0xD8.
        assert!(jpeg.len() > 20);
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
    }
}
