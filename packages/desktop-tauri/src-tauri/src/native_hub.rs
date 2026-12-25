//! Shared authenticated loopback HTTP + WebSocket hub for native desktop plugin capabilities.
//!
//! Hosts three isolated, token-authenticated endpoints bound strictly to `127.0.0.1`:
//! 1. `/capture/{session_id}?token=...` — binary JPEG frame stream for screen/window capture.
//! 2. `/overlay/{overlay_id}?token=...` & `/overlay-ws/{overlay_id}?token=...` — transparent
//!    overlay window HTML + low-latency bidirectional control/message bridge.
//! 3. `/surface/{surface_id}?token=...` & `/surface-ws/{surface_id}?token=...` — secure-origin
//!    `http://127.0.0.1` HTML + bidirectional bridge for native `WebRTC` / camera / AEC surfaces.
//!
//! Neither overlay windows nor media surfaces receive Tauri IPC permissions; all host messaging
//! passes through per-resource 256-bit random tokens over loopback `WebSockets`.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_EXPOSE_HEADERS, CACHE_CONTROL, CONTENT_TYPE,
};
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_util::{SinkExt, StreamExt};
use rand::RngCore;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Manager};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot, watch};
use tracing::{debug, warn};

use crate::error::{DesktopError, DesktopResult};

const MAX_OUTBOUND_QUEUE: usize = 256;
const FRAME_LONG_POLL_TIMEOUT_MS: u64 = 1500;

/// Sequenced JPEG frame broadcast by [`crate::capture::CaptureHost`] over [`NativeHub`].
#[derive(Debug, Clone)]
pub(crate) struct CaptureFrame {
    pub(crate) seq: u64,
    pub(crate) jpeg: Arc<Vec<u8>>,
}

/// Registered capture endpoints returned to [`crate::capture::CaptureHost`].
#[derive(Debug, Clone)]
pub(crate) struct RegisteredCapture {
    pub(crate) ws_url: String,
    pub(crate) frame_url: String,
}

/// Handle to a running loopback HTTP/WS server started lazily by [`NativeHub`].
struct HubServer {
    origin: String,
    ws_origin: String,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

struct CaptureEntry {
    token: String,
    frames: watch::Receiver<Option<CaptureFrame>>,
}

/// Host-registered callback invoked when an overlay or surface sends a `__piguControl` payload.
pub(crate) type BridgeControlHandler = Arc<dyn Fn(&str, &Value) + Send + Sync>;

struct BridgeEntry {
    token: String,
    html: String,
    ipc_name: &'static str,
    window_label: Option<String>,
    outbound_tx: Option<mpsc::Sender<String>>,
    pending_outbound: VecDeque<String>,
    control_handler: Option<BridgeControlHandler>,
    app: AppHandle,
}

/// Result delivered to a waiting desktop plugin when the system browser redirects to
/// `http://127.0.0.1:<port>/oauth/callback`.
#[derive(Debug, Clone)]
pub(crate) struct OAuthCallbackPayload {
    pub(crate) code: Option<String>,
    pub(crate) state: String,
    pub(crate) error: Option<String>,
    pub(crate) error_description: Option<String>,
}

#[derive(Deserialize)]
struct OAuthCallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

/// Shared registry backing capture frame streams, transparent overlays, secure media surfaces,
/// and single-use RFC 8252 OAuth loopback callbacks.
pub struct NativeHub {
    server: tokio::sync::Mutex<Option<HubServer>>,
    captures: Arc<Mutex<HashMap<String, CaptureEntry>>>,
    bridges: Arc<Mutex<HashMap<String, BridgeEntry>>>,
    oauth_flows: Arc<Mutex<HashMap<String, oneshot::Sender<OAuthCallbackPayload>>>>,
}

#[derive(Clone)]
struct HubRouterState {
    captures: Arc<Mutex<HashMap<String, CaptureEntry>>>,
    bridges: Arc<Mutex<HashMap<String, BridgeEntry>>>,
    oauth_flows: Arc<Mutex<HashMap<String, oneshot::Sender<OAuthCallbackPayload>>>>,
}

#[derive(Deserialize)]
struct TokenQuery {
    token: Option<String>,
    #[serde(default)]
    after: Option<u64>,
}

/// Registered overlay or media surface URLs returned to callers.
#[derive(Debug, Clone)]
pub(crate) struct RegisteredBridge {
    pub(crate) http_url: String,
    pub(crate) ws_url: String,
    pub(crate) origin: String,
}

impl NativeHub {
    /// Creates an idle hub; the loopback listener binds lazily on first use.
    #[must_use]
    pub fn new() -> Self {
        Self {
            server: tokio::sync::Mutex::new(None),
            captures: Arc::new(Mutex::new(HashMap::new())),
            bridges: Arc::new(Mutex::new(HashMap::new())),
            oauth_flows: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Ensures the loopback server is running and returns `(http_origin, ws_origin)`.
    pub(crate) async fn ensure_origin(&self) -> DesktopResult<(String, String)> {
        let mut guard = self.server.lock().await;
        if let Some(existing) = guard.as_ref() {
            return Ok((existing.origin.clone(), existing.ws_origin.clone()));
        }

        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let origin = format!("http://127.0.0.1:{port}");
        let ws_origin = format!("ws://127.0.0.1:{port}");

        let router_state = HubRouterState {
            captures: Arc::clone(&self.captures),
            bridges: Arc::clone(&self.bridges),
            oauth_flows: Arc::clone(&self.oauth_flows),
        };

        let app = Router::new()
            .route("/capture/{id}", get(handle_capture_ws))
            .route("/capture-frame/{id}", get(handle_capture_frame_http))
            .route("/overlay/{id}", get(handle_bridge_html))
            .route("/overlay-ws/{id}", get(handle_bridge_ws))
            .route("/surface/{id}", get(handle_bridge_html))
            .route("/surface-ws/{id}", get(handle_bridge_ws))
            .route("/oauth/callback", get(handle_oauth_callback))
            .with_state(router_state);

        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        tokio::spawn(async move {
            let server = axum::serve(listener, app).with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            });
            if let Err(err) = server.await {
                warn!("native hub loopback server exited with error: {err}");
            }
        });

        debug!(origin = %origin, "started native desktop hub loopback server");
        *guard = Some(HubServer {
            origin: origin.clone(),
            ws_origin: ws_origin.clone(),
            shutdown_tx: Some(shutdown_tx),
        });
        Ok((origin, ws_origin))
    }

    /// Registers a capture frame stream and returns its authenticated WebSocket and HTTP URLs.
    pub(crate) async fn register_capture(
        &self,
        session_id: &str,
        frames: watch::Receiver<Option<CaptureFrame>>,
    ) -> DesktopResult<RegisteredCapture> {
        let (http_origin, ws_origin) = self.ensure_origin().await?;
        let token = generate_token();
        let ws_url = format!("{ws_origin}/capture/{session_id}?token={token}");
        let frame_url = format!("{http_origin}/capture-frame/{session_id}?token={token}");

        let mut guard = self
            .captures
            .lock()
            .map_err(|_| DesktopError::Sidecar("native hub capture lock poisoned".into()))?;
        guard.insert(session_id.to_owned(), CaptureEntry { token, frames });
        Ok(RegisteredCapture { ws_url, frame_url })
    }

    /// Unregisters a capture stream so future WebSocket connections are rejected.
    pub(crate) fn unregister_capture(&self, session_id: &str) {
        if let Ok(mut guard) = self.captures.lock() {
            guard.remove(session_id);
        }
    }

    /// Registers an overlay or secure-origin surface page and returns its authenticated URLs.
    pub(crate) async fn register_bridge(
        &self,
        app: AppHandle,
        id: &str,
        kind: BridgeKind,
        raw_html: &str,
        window_label: Option<String>,
    ) -> DesktopResult<RegisteredBridge> {
        self.register_bridge_with_control(app, id, kind, raw_html, window_label, None)
            .await
    }

    /// Registers an overlay or secure-origin surface page with an optional `__piguControl` handler.
    pub(crate) async fn register_bridge_with_control(
        &self,
        app: AppHandle,
        id: &str,
        kind: BridgeKind,
        raw_html: &str,
        window_label: Option<String>,
        control_handler: Option<BridgeControlHandler>,
    ) -> DesktopResult<RegisteredBridge> {
        let (origin, ws_origin) = self.ensure_origin().await?;
        let token = generate_token();
        let (http_path, ws_path, ipc_name, injected) = match kind {
            BridgeKind::Overlay => (
                format!("/overlay/{id}"),
                format!("/overlay-ws/{id}"),
                "desktop.overlay",
                inject_overlay_bridge(raw_html, &ws_origin, id, &token),
            ),
            BridgeKind::Surface => (
                format!("/surface/{id}"),
                format!("/surface-ws/{id}"),
                "desktop.media",
                inject_surface_bridge(raw_html, &origin, &ws_origin, id, &token),
            ),
        };

        let http_url = format!("{origin}{http_path}?token={token}");
        let ws_url = format!("{ws_origin}{ws_path}?token={token}");

        let mut guard = self
            .bridges
            .lock()
            .map_err(|_| DesktopError::Sidecar("native hub bridge lock poisoned".into()))?;
        guard.insert(
            id.to_owned(),
            BridgeEntry {
                token: token.clone(),
                html: injected,
                ipc_name,
                window_label,
                outbound_tx: None,
                pending_outbound: VecDeque::new(),
                control_handler,
                app,
            },
        );

        Ok(RegisteredBridge {
            http_url,
            ws_url,
            origin,
        })
    }

    /// Sends a JSON payload from the main renderer to a connected overlay or media surface.
    ///
    /// If the bridge's WebSocket has not finished connecting yet, the message is buffered in FIFO
    /// order (up to [`MAX_OUTBOUND_QUEUE`]) and flushed immediately once the socket opens.
    pub(crate) fn send_bridge_message(&self, id: &str, payload: &Value) -> DesktopResult<bool> {
        let encoded = serde_json::to_string(payload)?;
        let mut guard = self
            .bridges
            .lock()
            .map_err(|_| DesktopError::Sidecar("native hub bridge lock poisoned".into()))?;
        let Some(entry) = guard.get_mut(id) else {
            return Ok(false);
        };
        if let Some(sender) = entry.outbound_tx.as_ref()
            && !sender.is_closed()
        {
            return Ok(sender.try_send(encoded).is_ok());
        }
        queue_pending_message(&mut entry.pending_outbound, encoded);
        Ok(true)
    }

    /// Unregisters an overlay or surface and drops any active WebSocket outbound sender.
    pub(crate) fn unregister_bridge(&self, id: &str) {
        if let Ok(mut guard) = self.bridges.lock() {
            guard.remove(id);
        }
    }

    /// Registers a single-use RFC 8252 loopback OAuth callback keyed by `state` and returns
    /// `(redirect_uri, receiver)`.
    pub(crate) async fn register_oauth_callback(
        &self,
        state: &str,
    ) -> DesktopResult<(String, oneshot::Receiver<OAuthCallbackPayload>)> {
        let (origin, _) = self.ensure_origin().await?;
        let (tx, rx) = oneshot::channel();
        let mut guard = self
            .oauth_flows
            .lock()
            .map_err(|_| DesktopError::Sidecar("native hub oauth lock poisoned".into()))?;
        guard.insert(state.to_owned(), tx);
        Ok((format!("{origin}/oauth/callback"), rx))
    }

    /// Cancels and removes a pending OAuth loopback callback listener.
    pub(crate) fn unregister_oauth_callback(&self, state: &str) {
        if let Ok(mut guard) = self.oauth_flows.lock() {
            guard.remove(state);
        }
    }

    /// Shuts down the loopback server and clears all registered streams, bridges, and OAuth flows.
    pub async fn shutdown(&self) {
        if let Ok(mut guard) = self.captures.lock() {
            guard.clear();
        }
        if let Ok(mut guard) = self.bridges.lock() {
            guard.clear();
        }
        if let Ok(mut guard) = self.oauth_flows.lock() {
            guard.clear();
        }
        let mut server = self.server.lock().await;
        if let Some(mut running) = server.take()
            && let Some(tx) = running.shutdown_tx.take()
        {
            let _ = tx.send(());
        }
    }
}

impl Default for NativeHub {
    fn default() -> Self {
        Self::new()
    }
}

/// Identifies whether a registered loopback page is a transparent overlay or media surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BridgeKind {
    Overlay,
    Surface,
}

async fn handle_capture_ws(
    Path(id): Path<String>,
    Query(query): Query<TokenQuery>,
    State(state): State<HubRouterState>,
    ws: WebSocketUpgrade,
) -> Response {
    let rx = {
        let Ok(guard) = state.captures.lock() else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        let Some(entry) = guard.get(&id) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if !tokens_match(&entry.token, query.token.as_deref()) {
            return StatusCode::FORBIDDEN.into_response();
        }
        entry.frames.clone()
    };

    ws.on_upgrade(move |socket| stream_capture_frames(socket, rx))
}

async fn handle_capture_frame_http(
    Path(id): Path<String>,
    Query(query): Query<TokenQuery>,
    State(state): State<HubRouterState>,
) -> Response {
    let mut rx = {
        let Ok(guard) = state.captures.lock() else {
            return with_capture_cors(StatusCode::INTERNAL_SERVER_ERROR.into_response());
        };
        let Some(entry) = guard.get(&id) else {
            return with_capture_cors(StatusCode::NOT_FOUND.into_response());
        };
        if !tokens_match(&entry.token, query.token.as_deref()) {
            return with_capture_cors(StatusCode::FORBIDDEN.into_response());
        }
        entry.frames.clone()
    };

    let after = query.after.unwrap_or(0);
    let current = rx.borrow_and_update().clone();
    if let Some(frame) = current
        && frame.seq > after
    {
        return build_jpeg_frame_response(&frame);
    }

    match tokio::time::timeout(
        std::time::Duration::from_millis(FRAME_LONG_POLL_TIMEOUT_MS),
        rx.changed(),
    )
    .await
    {
        Ok(Ok(())) => {
            let latest = rx.borrow_and_update().clone();
            if let Some(frame) = latest {
                return build_jpeg_frame_response(&frame);
            }
            with_capture_cors(StatusCode::NO_CONTENT.into_response())
        }
        Ok(Err(_)) => with_capture_cors(StatusCode::GONE.into_response()),
        Err(_) => with_capture_cors(StatusCode::NO_CONTENT.into_response()),
    }
}

fn build_jpeg_frame_response(frame: &CaptureFrame) -> Response {
    let mut resp = frame.jpeg.as_slice().to_vec().into_response();
    let headers = resp.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(seq_val) = HeaderValue::from_str(&frame.seq.to_string()) {
        headers.insert(HeaderName::from_static("x-frame-seq"), seq_val);
    }
    with_capture_cors(resp)
}

fn with_capture_cors(mut resp: Response) -> Response {
    let headers = resp.headers_mut();
    headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    headers.insert(
        ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("X-Frame-Seq"),
    );
    resp
}

async fn stream_capture_frames(
    mut socket: WebSocket,
    mut rx: watch::Receiver<Option<CaptureFrame>>,
) {
    // Send latest frame immediately if one is already buffered (clone before awaiting so `Ref` drops).
    let initial = rx.borrow().clone();
    if let Some(frame) = initial
        && socket
            .send(Message::Binary(frame.jpeg.as_slice().to_vec().into()))
            .await
            .is_err()
    {
        return;
    }

    loop {
        tokio::select! {
            changed = rx.changed() => {
                if changed.is_err() {
                    break;
                }
                let latest = rx.borrow_and_update().clone();
                if let Some(frame) = latest
                    && socket.send(Message::Binary(frame.jpeg.as_slice().to_vec().into())).await.is_err()
                {
                    break;
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Ping(data))) => {
                        if socket.send(Message::Pong(data)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                    Some(Ok(_)) => {}
                }
            }
        }
    }
}

async fn handle_bridge_html(
    Path(id): Path<String>,
    Query(query): Query<TokenQuery>,
    State(state): State<HubRouterState>,
) -> Response {
    let html = {
        let Ok(guard) = state.bridges.lock() else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        let Some(entry) = guard.get(&id) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if !tokens_match(&entry.token, query.token.as_deref()) {
            return StatusCode::FORBIDDEN.into_response();
        }
        entry.html.clone()
    };

    let mut resp = html.into_response();
    resp.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

async fn handle_bridge_ws(
    Path(id): Path<String>,
    Query(query): Query<TokenQuery>,
    State(state): State<HubRouterState>,
    ws: WebSocketUpgrade,
) -> Response {
    let (tx, rx) = mpsc::channel::<String>(MAX_OUTBOUND_QUEUE);
    let context = {
        let Ok(mut guard) = state.bridges.lock() else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        let Some(entry) = guard.get_mut(&id) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if !tokens_match(&entry.token, query.token.as_deref()) {
            return StatusCode::FORBIDDEN.into_response();
        }
        while let Some(queued) = entry.pending_outbound.pop_front() {
            if tx.try_send(queued).is_err() {
                break;
            }
        }
        entry.outbound_tx = Some(tx);
        (
            entry.ipc_name,
            entry.window_label.clone(),
            entry.control_handler.clone(),
            entry.app.clone(),
        )
    };

    let bridges = Arc::clone(&state.bridges);
    ws.on_upgrade(move |socket| {
        run_bridge_ws(
            socket, rx, bridges, id, context.0, context.1, context.2, context.3,
        )
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_bridge_ws(
    socket: WebSocket,
    mut outbound_rx: mpsc::Receiver<String>,
    bridges: Arc<Mutex<HashMap<String, BridgeEntry>>>,
    id: String,
    ipc_name: &'static str,
    window_label: Option<String>,
    control_handler: Option<BridgeControlHandler>,
    app: AppHandle,
) {
    let (mut sink, mut stream) = socket.split();

    let _ = app.emit_to(
        "main",
        "desktop-event",
        json!({
            "_tag": "PluginEvent",
            "ipc": ipc_name,
            "name": "connected",
            "data": { "id": id },
        }),
    );

    let send_task = async {
        while let Some(text) = outbound_rx.recv().await {
            if sink.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
    };

    let recv_task = async {
        while let Some(Ok(msg)) = stream.next().await {
            match msg {
                Message::Text(text) => {
                    handle_bridge_incoming(
                        &app,
                        ipc_name,
                        window_label.as_deref(),
                        control_handler.as_ref(),
                        &id,
                        &text,
                    );
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    };

    tokio::select! {
        () = send_task => {}
        () = recv_task => {}
    }

    if let Ok(mut guard) = bridges.lock()
        && let Some(entry) = guard.get_mut(&id)
        && entry
            .outbound_tx
            .as_ref()
            .is_some_and(mpsc::Sender::is_closed)
    {
        entry.outbound_tx = None;
    }
}

fn handle_bridge_incoming(
    app: &AppHandle,
    ipc_name: &'static str,
    window_label: Option<&str>,
    control_handler: Option<&BridgeControlHandler>,
    id: &str,
    raw_text: &str,
) {
    let parsed: Value =
        serde_json::from_str(raw_text).unwrap_or_else(|_| Value::String(raw_text.to_owned()));

    if let Some(control) = parsed.get("__piguControl").and_then(Value::as_str) {
        if let Some(handler) = control_handler {
            handler(control, &parsed);
            return;
        }
        match control {
            "setIgnoreMouse" => {
                let ignore = parsed
                    .get("ignore")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                if let Some(label) = window_label
                    && let Some(win) = app.get_webview_window(label)
                {
                    let _ = win.set_ignore_cursor_events(ignore);
                }
            }
            "focus" => {
                if let Some(label) = window_label
                    && let Some(win) = app.get_webview_window(label)
                {
                    let _ = win.set_focus();
                }
            }
            "close" => {
                if let Some(label) = window_label
                    && let Some(win) = app.get_webview_window(label)
                {
                    let _ = win.close();
                }
            }
            _ => {}
        }
        return;
    }

    let _ = app.emit_to(
        "main",
        "desktop-event",
        json!({
            "_tag": "PluginEvent",
            "ipc": ipc_name,
            "name": "message",
            "data": {
                "id": id,
                "payload": parsed,
            },
        }),
    );
}

/// Generates a fresh `(state, code_verifier, code_challenge)` triple for RFC 7636 PKCE `S256`.
pub(crate) fn generate_oauth_pkce_params() -> (String, String, String) {
    let mut state_bytes = [0u8; 24];
    let mut verifier_bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut state_bytes);
    rand::rng().fill_bytes(&mut verifier_bytes);

    let state = URL_SAFE_NO_PAD.encode(state_bytes);
    let code_verifier = URL_SAFE_NO_PAD.encode(verifier_bytes);
    let digest = Sha256::digest(code_verifier.as_bytes());
    let code_challenge = URL_SAFE_NO_PAD.encode(digest);
    (state, code_verifier, code_challenge)
}

async fn handle_oauth_callback(
    Query(query): Query<OAuthCallbackQuery>,
    State(state): State<HubRouterState>,
) -> Response {
    let Some(oauth_state) = query
        .state
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return oauth_html_response(
            StatusCode::BAD_REQUEST,
            "授权回调无效",
            "缺少 state 参数，请从桌面端重新发起授权。",
            false,
        );
    };

    let sender = {
        let Ok(mut guard) = state.oauth_flows.lock() else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        guard.remove(oauth_state)
    };

    let Some(tx) = sender else {
        return oauth_html_response(
            StatusCode::GONE,
            "授权链接已过期",
            "该授权回调已使用或已超时，请返回 Pigu Desktop 重新发起授权。",
            false,
        );
    };

    let has_error = query.error.as_deref().is_some_and(|e| !e.trim().is_empty());
    let payload = OAuthCallbackPayload {
        code: query.code.filter(|c| !c.trim().is_empty()),
        state: oauth_state.to_owned(),
        error: query.error.filter(|e| !e.trim().is_empty()),
        error_description: query.error_description.filter(|d| !d.trim().is_empty()),
    };
    let _ = tx.send(payload);

    if has_error {
        return oauth_html_response(
            StatusCode::OK,
            "授权已取消",
            "已通知桌面客户端，你可以关闭此标签页。",
            true,
        );
    }

    oauth_html_response(
        StatusCode::OK,
        "授权已完成",
        "已安全返回 Pigu Desktop，你可以关闭此标签页。",
        true,
    )
}

fn oauth_html_response(status: StatusCode, title: &str, body: &str, auto_close: bool) -> Response {
    let close_script = if auto_close {
        "<script>setTimeout(function(){try{window.close();}catch(_){}},1200);</script>"
    } else {
        ""
    };
    let html = format!(
        "<!doctype html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\"/><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"/><title>{title}</title><style>:root{{color-scheme:light dark;}}body{{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,sans-serif;background:#0f1117;color:#f3f4f6;}}@media(prefers-color-scheme:light){{body{{background:#f8fafc;color:#111827;}} .card{{background:#ffffff;border-color:#e5e7eb;}} p{{color:#4b5563;}}}}.card{{max-width:380px;width:calc(100% - 32px);padding:24px 28px;border-radius:14px;border:1px solid rgba(255,255,255,0.12);background:#181b22;text-align:center;box-shadow:0 16px 40px rgba(0,0,0,0.28);}}h1{{margin:0 0 8px;font-size:18px;font-weight:600;}}p{{margin:0;font-size:13.5px;line-height:1.55;color:#9ca3af;}}</style>{close_script}</head><body><div class=\"card\"><h1>{title}</h1><p>{body}</p></div></body></html>"
    );
    let mut response = (status, html).into_response();
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn queue_pending_message(queue: &mut VecDeque<String>, encoded: String) {
    while queue.len() >= MAX_OUTBOUND_QUEUE {
        let _ = queue.pop_front();
    }
    queue.push_back(encoded);
}

fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn tokens_match(expected: &str, supplied: Option<&str>) -> bool {
    let Some(candidate) = supplied else {
        return false;
    };
    if expected.len() != candidate.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in expected.bytes().zip(candidate.bytes()) {
        diff |= a ^ b;
    }
    diff == 0
}

/// Injects `window.piguOverlay` and transparent default styles into plugin overlay HTML.
pub(crate) fn inject_overlay_bridge(
    raw_html: &str,
    ws_origin: &str,
    id: &str,
    token: &str,
) -> String {
    let ws_url = format!("{ws_origin}/overlay-ws/{id}?token={token}");
    let ws_json = serde_json::to_string(&ws_url).unwrap_or_else(|_| "\"\"".to_owned());
    let id_json = serde_json::to_string(id).unwrap_or_else(|_| "\"\"".to_owned());
    let snippet = format!(
        r"<style>html,body{{background:transparent!important;margin:0;padding:0;overflow:hidden;}}</style><script>(function(){{const wsUrl={ws_json};const id={id_json};const listeners=new Set();const queue=[];let ws=null;function flush(){{if(!ws||ws.readyState!==1)return;while(queue.length)ws.send(queue.shift());}}function connect(){{ws=new WebSocket(wsUrl);ws.onopen=flush;ws.onmessage=function(ev){{let data=ev.data;try{{data=JSON.parse(ev.data);}}catch{{}}listeners.forEach(function(fn){{try{{fn(data);}}catch{{}}}});}};ws.onclose=function(){{setTimeout(connect,400);}};}}connect();function rawSend(obj){{const s=JSON.stringify(obj);if(ws&&ws.readyState===1)ws.send(s);else queue.push(s);}}window.piguOverlay={{id:id,send:function(payload){{rawSend(payload);}},onMessage:function(fn){{listeners.add(fn);return function(){{listeners.delete(fn);}};}},setIgnoreMouse:function(ignore){{rawSend({{__piguControl:'setIgnoreMouse',ignore:Boolean(ignore)}});}},setInteractiveRects:function(rects){{rawSend({{__piguControl:'setInteractiveRects',rects:Array.isArray(rects)?rects:[]}});}},focus:function(){{rawSend({{__piguControl:'focus'}});}},close:function(){{rawSend({{__piguControl:'close'}});}}}};}})();</script>"
    );
    inject_into_head(raw_html, &snippet)
}

/// Injects `window.piguSurface` bidirectional bridge into secure-origin `http://127.0.0.1` surface HTML.
pub(crate) fn inject_surface_bridge(
    raw_html: &str,
    origin: &str,
    ws_origin: &str,
    id: &str,
    token: &str,
) -> String {
    let ws_url = format!("{ws_origin}/surface-ws/{id}?token={token}");
    let ws_json = serde_json::to_string(&ws_url).unwrap_or_else(|_| "\"\"".to_owned());
    let origin_json = serde_json::to_string(origin).unwrap_or_else(|_| "\"\"".to_owned());
    let id_json = serde_json::to_string(id).unwrap_or_else(|_| "\"\"".to_owned());
    let snippet = format!(
        r"<script>(function(){{const wsUrl={ws_json};const origin={origin_json};const id={id_json};const listeners=new Set();const queue=[];let ws=null;function flush(){{if(!ws||ws.readyState!==1)return;while(queue.length)ws.send(queue.shift());}}function connect(){{ws=new WebSocket(wsUrl);ws.onopen=flush;ws.onmessage=function(ev){{let data=ev.data;try{{data=JSON.parse(ev.data);}}catch{{}}listeners.forEach(function(fn){{try{{fn(data);}}catch{{}}}});}};ws.onclose=function(){{setTimeout(connect,400);}};}}connect();window.piguSurface={{id:id,origin:origin,send:function(payload){{const s=JSON.stringify(payload);if(ws&&ws.readyState===1)ws.send(s);else queue.push(s);}},onMessage:function(fn){{listeners.add(fn);return function(){{listeners.delete(fn);}};}}}};}})();</script>"
    );
    inject_into_head(raw_html, &snippet)
}

fn inject_into_head(raw_html: &str, snippet: &str) -> String {
    let lower = raw_html.to_ascii_lowercase();
    if let Some(pos) = lower.find("<head>") {
        let insert_at = pos + "<head>".len();
        let mut out = String::with_capacity(raw_html.len() + snippet.len());
        out.push_str(&raw_html[..insert_at]);
        out.push_str(snippet);
        out.push_str(&raw_html[insert_at..]);
        return out;
    }
    if let Some(pos) = lower.find("<html")
        && let Some(gt) = raw_html[pos..].find('>')
    {
        let insert_at = pos + gt + 1;
        let mut out = String::with_capacity(raw_html.len() + snippet.len() + 13);
        out.push_str(&raw_html[..insert_at]);
        out.push_str("<head>");
        out.push_str(snippet);
        out.push_str("</head>");
        out.push_str(&raw_html[insert_at..]);
        return out;
    }
    format!("<!doctype html><html><head>{snippet}</head><body>{raw_html}</body></html>")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_token_comparison_rejects_mismatches() {
        assert!(tokens_match("abcdef0123", Some("abcdef0123")));
        assert!(!tokens_match("abcdef0123", Some("abcdef0124")));
        assert!(!tokens_match("abcdef0123", Some("abcdef")));
        assert!(!tokens_match("abcdef0123", None));
    }

    #[test]
    fn injects_overlay_bridge_into_full_and_fragment_html() {
        let full = "<!doctype html><html><head><title>A</title></head><body>hi</body></html>";
        let injected = inject_overlay_bridge(full, "ws://127.0.0.1:9999", "ov-1", "tok123");
        assert!(injected.contains("window.piguOverlay"));
        assert!(injected.contains("setInteractiveRects"));
        assert!(injected.contains("ws://127.0.0.1:9999/overlay-ws/ov-1?token=tok123"));
        assert!(injected.contains("<title>A</title>"));

        let fragment = "<canvas id='c'></canvas>";
        let wrapped = inject_overlay_bridge(fragment, "ws://127.0.0.1:9999", "ov-2", "tok456");
        assert!(wrapped.starts_with("<!doctype html><html><head>"));
        assert!(wrapped.contains("window.piguOverlay"));
        assert!(wrapped.contains("<canvas id='c'></canvas>"));
    }

    #[test]
    fn injects_surface_bridge_with_origin() {
        let html = "<html><body><div>camera</div></body></html>";
        let injected = inject_surface_bridge(
            html,
            "http://127.0.0.1:8123",
            "ws://127.0.0.1:8123",
            "surf-1",
            "tok789",
        );
        assert!(injected.contains("window.piguSurface"));
        assert!(injected.contains("http://127.0.0.1:8123"));
        assert!(injected.contains("ws://127.0.0.1:8123/surface-ws/surf-1?token=tok789"));
    }

    #[test]
    fn pending_outbound_queue_preserves_fifo_and_bounds_capacity() {
        let mut queue = VecDeque::new();
        for idx in 0..(MAX_OUTBOUND_QUEUE + 5) {
            queue_pending_message(&mut queue, format!("msg-{idx}"));
        }
        assert_eq!(queue.len(), MAX_OUTBOUND_QUEUE);
        assert_eq!(queue.front().map(String::as_str), Some("msg-5"));
        assert_eq!(
            queue.back().map(String::as_str),
            Some(format!("msg-{}", MAX_OUTBOUND_QUEUE + 4).as_str())
        );
    }

    #[test]
    fn builds_jpeg_frame_http_response_with_cors_and_seq() {
        let frame = CaptureFrame {
            seq: 42,
            jpeg: Arc::new(vec![0xFF, 0xD8, 0xFF, 0xD9]),
        };
        let resp = build_jpeg_frame_response(&frame);
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("image/jpeg")
        );
        assert_eq!(
            resp.headers()
                .get(ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|v| v.to_str().ok()),
            Some("*")
        );
        assert_eq!(
            resp.headers()
                .get("x-frame-seq")
                .and_then(|v| v.to_str().ok()),
            Some("42")
        );
    }

    #[test]
    fn generates_valid_pkce_s256_challenge() {
        let (state, verifier, challenge) = generate_oauth_pkce_params();
        assert_eq!(state.len(), 32);
        assert_eq!(verifier.len(), 43);
        assert_eq!(challenge.len(), 43);
        let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        assert_eq!(challenge, expected);
    }
}
