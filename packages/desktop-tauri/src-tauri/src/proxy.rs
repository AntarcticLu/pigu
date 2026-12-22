//! In-process loopback reverse proxy supporting HTTP, unbuffered SSE streaming, and `WebSockets`.
//!
//! Used by:
//! 1. The Pigu backend sidecar proxy (injects `Authorization: Basic ...` in Rust so the password
//!    never crosses into the renderer `WebView`, and adds clean loopback CORS headers).
//! 2. SSH tunnel proxies (injects `Authorization: Basic ...` and loopback CORS headers).
//! 3. Embedded VS Code (`code serve-web`) proxies (dynamic upstream routing, preserved `Host` /
//!    `Cookie` / `Origin` headers for VS Code's WebSocket RPC, root-HTML patching, and optional
//!    extra `axum::Router` for `/__pigu_bridge/*`).

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use axum::Router;
use axum::body::Body;
use axum::extract::FromRequestParts;
use axum::extract::ws::{CloseFrame, Message as AxumWsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Request, State};
use axum::http::header::{
    ACCEPT_ENCODING, ACCEPT_LANGUAGE, ACCESS_CONTROL_ALLOW_CREDENTIALS,
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
    ACCESS_CONTROL_REQUEST_HEADERS, AUTHORIZATION, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE,
    COOKIE, HOST, ORIGIN, SET_COOKIE, UPGRADE, USER_AGENT,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::Message as TungMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tracing::{debug, warn};

use crate::error::{DesktopError, DesktopResult};

/// Optional HTML transformer invoked on root `text/html` upstream responses.
pub(crate) type HtmlPatcher = Arc<dyn Fn(String) -> String + Send + Sync>;

/// Running loopback reverse proxy handle.
pub(crate) struct LoopbackProxy {
    /// Local loopback origin, e.g. `http://127.0.0.1:54321`.
    pub(crate) origin: String,
    /// Bound loopback TCP port.
    pub(crate) port: u16,
    upstream: Arc<RwLock<Option<String>>>,
    cookie_jar: Option<Arc<RwLock<HashMap<String, String>>>>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl LoopbackProxy {
    /// Updates the upstream HTTP origin dynamically (e.g. when `code serve-web` starts or restarts).
    pub(crate) fn set_upstream(&self, upstream_origin: Option<String>) {
        let normalized = upstream_origin.map(|u| u.trim_end_matches('/').to_owned());
        let changed = self.upstream.write().is_ok_and(|mut guard| {
            let prev = guard.as_deref();
            let next = normalized.as_deref();
            let is_different = prev != next;
            *guard = normalized;
            is_different
        });
        if changed
            && let Some(jar) = &self.cookie_jar
            && let Ok(mut map) = jar.write()
        {
            map.clear();
        }
    }

    /// Stops the proxy server cleanly.
    pub(crate) fn stop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for LoopbackProxy {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Configuration for [`spawn_loopback_proxy`] and [`spawn_loopback_proxy_with_routes`].
pub(crate) struct ProxyConfig {
    /// Upstream HTTP origin (e.g. `http://127.0.0.1:4096`), or empty to start in dynamic mode.
    pub(crate) upstream_origin: String,
    /// Optional `Authorization` header value injected on every upstream HTTP & WebSocket request.
    pub(crate) authorization: Option<String>,
    /// Maintains an isolated per-proxy cookie jar (captures upstream `Set-Cookie` values and merges
    /// them into outgoing HTTP & WebSocket `Cookie` headers). Prevents cross-port cookie collisions
    /// on `127.0.0.1` when local and remote SSH VS Code instances run concurrently.
    pub(crate) isolate_cookies: bool,
    /// Optional HTML body transformer applied only to root `GET /` / `GET /?...` HTML responses.
    pub(crate) html_patcher: Option<HtmlPatcher>,
    /// Whether to add permissive loopback CORS headers for renderer requests.
    pub(crate) enable_cors: bool,
    /// Whether to preserve the incoming `Host` header (required by VS Code `serve-web`).
    pub(crate) preserve_host: bool,
    /// Preferred loopback port (falls back to an ephemeral port if already in use).
    pub(crate) preferred_port: Option<u16>,
}

#[derive(Clone)]
struct ProxyState {
    upstream: Arc<RwLock<Option<String>>>,
    authorization: Option<String>,
    cookie_jar: Option<Arc<RwLock<HashMap<String, String>>>>,
    html_patcher: Option<HtmlPatcher>,
    enable_cors: bool,
    preserve_host: bool,
    client: reqwest::Client,
}

impl ProxyState {
    fn current_upstream(&self) -> Option<String> {
        self.upstream.read().ok().and_then(|g| g.clone())
    }
}

/// Spawns a loopback-only reverse proxy bound to an ephemeral (or preferred) port on `127.0.0.1`.
pub(crate) async fn spawn_loopback_proxy(config: ProxyConfig) -> DesktopResult<LoopbackProxy> {
    spawn_loopback_proxy_with_routes(config, None).await
}

/// Spawns a loopback-only reverse proxy with optional extra routes mounted ahead of the proxy fallback.
pub(crate) async fn spawn_loopback_proxy_with_routes(
    config: ProxyConfig,
    extra_routes: Option<Router>,
) -> DesktopResult<LoopbackProxy> {
    let listener = bind_loopback(config.preferred_port).await?;
    let port = listener.local_addr()?.port();
    let origin = format!("http://127.0.0.1:{port}");

    let initial_upstream = {
        let trimmed = config.upstream_origin.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        }
    };
    let upstream = Arc::new(RwLock::new(initial_upstream));

    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|err| {
            DesktopError::Sidecar(format!("failed to create proxy http client: {err}"))
        })?;

    let cookie_jar = config
        .isolate_cookies
        .then(|| Arc::new(RwLock::new(HashMap::new())));

    let state = ProxyState {
        upstream: Arc::clone(&upstream),
        authorization: config.authorization,
        cookie_jar: cookie_jar.clone(),
        html_patcher: config.html_patcher,
        enable_cors: config.enable_cors,
        preserve_host: config.preserve_host,
        client,
    };

    let proxy_router = Router::new().fallback(proxy_handler).with_state(state);
    let mut app = match extra_routes {
        Some(routes) => routes.merge(proxy_router),
        None => proxy_router,
    };
    if config.enable_cors {
        app = app.layer(middleware::from_fn(cors_middleware));
    }

    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        let server = axum::serve(listener, app).with_graceful_shutdown(async {
            let _ = shutdown_rx.await;
        });
        if let Err(err) = server.await {
            warn!("loopback proxy exited with error: {err}");
        }
    });

    Ok(LoopbackProxy {
        origin,
        port,
        upstream,
        cookie_jar,
        shutdown_tx: Some(shutdown_tx),
    })
}

async fn cors_middleware(req: Request, next: Next) -> Response {
    let req_origin = req
        .headers()
        .get(ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let req_cors_headers = req
        .headers()
        .get(ACCESS_CONTROL_REQUEST_HEADERS)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    if req.method() == Method::OPTIONS {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        apply_cors(
            resp.headers_mut(),
            req_origin.as_deref(),
            req_cors_headers.as_deref(),
        );
        return resp;
    }

    let mut resp = next.run(req).await;
    if resp.status() != StatusCode::SWITCHING_PROTOCOLS {
        let cors_keys: Vec<HeaderName> = resp
            .headers()
            .keys()
            .filter(|name| is_cors_header(name))
            .cloned()
            .collect();
        for key in cors_keys {
            resp.headers_mut().remove(key);
        }
        apply_cors(
            resp.headers_mut(),
            req_origin.as_deref(),
            req_cors_headers.as_deref(),
        );
    }
    resp
}

async fn bind_loopback(preferred_port: Option<u16>) -> std::io::Result<TcpListener> {
    if let Some(port) = preferred_port
        && port > 0
        && let Ok(listener) = TcpListener::bind(("127.0.0.1", port)).await
    {
        return Ok(listener);
    }
    TcpListener::bind(("127.0.0.1", 0)).await
}

async fn proxy_handler(State(state): State<ProxyState>, req: Request) -> Response {
    let req_origin = req
        .headers()
        .get(ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let req_cors_headers = req
        .headers()
        .get(ACCESS_CONTROL_REQUEST_HEADERS)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    if state.enable_cors && req.method() == Method::OPTIONS {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        apply_cors(
            resp.headers_mut(),
            req_origin.as_deref(),
            req_cors_headers.as_deref(),
        );
        return resp;
    }

    let Some(upstream_origin) = state.current_upstream() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "upstream server is not running",
        )
            .into_response();
    };

    let path_and_query = req
        .uri()
        .path_and_query()
        .map_or("/", http::uri::PathAndQuery::as_str)
        .to_owned();

    let is_ws = req
        .headers()
        .get(UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));

    if is_ws {
        let (mut parts, _body) = req.into_parts();
        let protocols: Vec<String> = parts
            .headers
            .get_all("sec-websocket-protocol")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|s| s.split(','))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();

        let raw_cookie = parts
            .headers
            .get_all(COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect::<Vec<_>>()
            .join("; ");
        let forwarded_cookie = match &state.cookie_jar {
            Some(jar) => merge_cookie_header(&raw_cookie, jar),
            None => raw_cookie,
        };
        let forwarded_origin = parts
            .headers
            .get(ORIGIN)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let forwarded_host = if state.preserve_host {
            parts
                .headers
                .get(HOST)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        } else {
            None
        };
        let forwarded_ua = parts
            .headers
            .get(USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);

        let Ok(ws_upgrade) = WebSocketUpgrade::from_request_parts(&mut parts, &state).await else {
            return (StatusCode::BAD_REQUEST, "invalid websocket upgrade").into_response();
        };

        let upstream_ws_origin = http_to_ws_origin(&upstream_origin);
        let target_ws_url = format!("{upstream_ws_origin}{path_and_query}");
        let auth = state.authorization.clone();
        let upgrade = if protocols.is_empty() {
            ws_upgrade
        } else {
            ws_upgrade.protocols(protocols.clone())
        };

        let ws_headers = WsForwardHeaders {
            authorization: auth,
            cookie: (!forwarded_cookie.is_empty()).then_some(forwarded_cookie),
            origin: forwarded_origin,
            host: forwarded_host,
            user_agent: forwarded_ua,
            protocols,
        };

        return upgrade.on_upgrade(move |socket| async move {
            bridge_websocket(socket, &target_ws_url, &ws_headers).await;
        });
    }

    let is_root_html_request = state.html_patcher.is_some()
        && req.method() == Method::GET
        && (path_and_query == "/" || path_and_query.starts_with("/?"));

    let target_url = format!("{upstream_origin}{path_and_query}");
    let method = req.method().clone();
    let incoming_headers = req.headers().clone();

    let mut upstream_req = state.client.request(method.clone(), &target_url);

    let incoming_cookie = incoming_headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect::<Vec<_>>()
        .join("; ");

    for (name, value) in &incoming_headers {
        if is_hop_by_hop(name) || *name == CONTENT_LENGTH {
            continue;
        }
        if !state.preserve_host && *name == HOST {
            continue;
        }
        if state.authorization.is_some() && *name == AUTHORIZATION {
            continue;
        }
        if state.cookie_jar.is_some() && *name == COOKIE {
            continue;
        }
        if is_root_html_request && (*name == ACCEPT_ENCODING || *name == ACCEPT_LANGUAGE) {
            continue;
        }
        upstream_req = upstream_req.header(name, value);
    }

    if is_root_html_request {
        upstream_req = upstream_req
            .header(ACCEPT_ENCODING, "identity")
            .header(ACCEPT_LANGUAGE, "en");
    }

    if let Some(auth) = &state.authorization {
        upstream_req = upstream_req.header(AUTHORIZATION, auth);
    }

    if let Some(jar) = &state.cookie_jar {
        let merged = merge_cookie_header(&incoming_cookie, jar);
        if !merged.is_empty() {
            upstream_req = upstream_req.header(COOKIE, merged);
        }
    }

    if !matches!(method, Method::GET | Method::HEAD) {
        let body_stream = req.into_body().into_data_stream();
        upstream_req = upstream_req.body(reqwest::Body::wrap_stream(body_stream));
    }

    let upstream_resp = match upstream_req.send().await {
        Ok(resp) => resp,
        Err(err) => {
            warn!("upstream proxy request failed ({target_url}): {err}");
            let mut resp = (
                StatusCode::BAD_GATEWAY,
                format!("upstream unreachable: {err}"),
            )
                .into_response();
            if state.enable_cors {
                apply_cors(
                    resp.headers_mut(),
                    req_origin.as_deref(),
                    req_cors_headers.as_deref(),
                );
            }
            return resp;
        }
    };

    let status = upstream_resp.status();
    let upstream_headers = upstream_resp.headers().clone();

    if let Some(jar) = &state.cookie_jar {
        record_set_cookies(&upstream_headers, jar);
    }

    let is_html = upstream_headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/html"));
    let should_patch_html =
        is_root_html_request && status == StatusCode::OK && is_html && state.html_patcher.is_some();

    let mut resp_builder = Response::builder().status(status);
    let headers_mut = resp_builder.headers_mut();

    if let Some(headers) = headers_mut {
        for (name, value) in &upstream_headers {
            if is_hop_by_hop(name) {
                continue;
            }
            if state.enable_cors && is_cors_header(name) {
                continue;
            }
            if should_patch_html && (*name == CONTENT_LENGTH || *name == CONTENT_ENCODING) {
                continue;
            }
            headers.append(name, value.clone());
        }
        if state.enable_cors {
            apply_cors(headers, req_origin.as_deref(), req_cors_headers.as_deref());
        }
    }

    let body = if should_patch_html && let Some(patcher) = &state.html_patcher {
        match upstream_resp.text().await {
            Ok(html) => Body::from(patcher(html)),
            Err(err) => {
                warn!("failed reading html for patching: {err}");
                return (StatusCode::BAD_GATEWAY, "failed reading upstream html").into_response();
            }
        }
    } else {
        Body::from_stream(upstream_resp.bytes_stream())
    };

    match resp_builder.body(body) {
        Ok(resp) => resp,
        Err(err) => (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response(),
    }
}

struct WsForwardHeaders {
    authorization: Option<String>,
    cookie: Option<String>,
    origin: Option<String>,
    host: Option<String>,
    user_agent: Option<String>,
    protocols: Vec<String>,
}

fn http_to_ws_origin(origin: &str) -> String {
    if let Some(rest) = origin.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = origin.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        origin.to_owned()
    }
}

async fn bridge_websocket(client_ws: WebSocket, target_ws_url: &str, headers: &WsForwardHeaders) {
    let mut request = match target_ws_url.into_client_request() {
        Ok(req) => req,
        Err(err) => {
            warn!("invalid upstream ws url ({target_ws_url}): {err}");
            return;
        }
    };

    if let Some(auth_val) = &headers.authorization
        && let Ok(header_val) = HeaderValue::from_str(auth_val)
    {
        request.headers_mut().insert(AUTHORIZATION, header_val);
    }
    if let Some(cookie) = &headers.cookie
        && let Ok(header_val) = HeaderValue::from_str(cookie)
    {
        request.headers_mut().insert(COOKIE, header_val);
    }
    if let Some(origin) = &headers.origin
        && let Ok(header_val) = HeaderValue::from_str(origin)
    {
        request.headers_mut().insert(ORIGIN, header_val);
    }
    if let Some(host) = &headers.host
        && let Ok(header_val) = HeaderValue::from_str(host)
    {
        request.headers_mut().insert(HOST, header_val);
    }
    if let Some(ua) = &headers.user_agent
        && let Ok(header_val) = HeaderValue::from_str(ua)
    {
        request.headers_mut().insert(USER_AGENT, header_val);
    }
    if !headers.protocols.is_empty()
        && let Ok(proto_val) = HeaderValue::from_str(&headers.protocols.join(", "))
    {
        request
            .headers_mut()
            .insert("Sec-WebSocket-Protocol", proto_val);
    }

    let mut ws_config = WebSocketConfig::default();
    ws_config.max_message_size = None;
    ws_config.max_frame_size = None;

    let (upstream_ws, _) =
        match tokio_tungstenite::connect_async_with_config(request, Some(ws_config), false).await {
            Ok(conn) => conn,
            Err(err) => {
                warn!("failed to connect upstream websocket ({target_ws_url}): {err}");
                return;
            }
        };

    debug!("bridged websocket to {target_ws_url}");
    let (mut client_sink, mut client_stream) = client_ws.split();
    let (mut upstream_sink, mut upstream_stream) = upstream_ws.split();

    let client_to_upstream = async {
        while let Some(Ok(msg)) = client_stream.next().await {
            let Some(mapped) = axum_to_tungstenite(msg) else {
                break;
            };
            if upstream_sink.send(mapped).await.is_err() {
                break;
            }
        }
    };

    let upstream_to_client = async {
        while let Some(Ok(msg)) = upstream_stream.next().await {
            let Some(mapped) = tungstenite_to_axum(msg) else {
                continue;
            };
            if client_sink.send(mapped).await.is_err() {
                break;
            }
        }
    };

    tokio::select! {
        () = client_to_upstream => {}
        () = upstream_to_client => {}
    }
}

fn axum_to_tungstenite(msg: AxumWsMessage) -> Option<TungMessage> {
    match msg {
        AxumWsMessage::Text(text) => Some(TungMessage::Text(text.as_str().into())),
        AxumWsMessage::Binary(bytes) => Some(TungMessage::Binary(bytes)),
        AxumWsMessage::Ping(bytes) => Some(TungMessage::Ping(bytes)),
        AxumWsMessage::Pong(bytes) => Some(TungMessage::Pong(bytes)),
        AxumWsMessage::Close(_) => None,
    }
}

fn tungstenite_to_axum(msg: TungMessage) -> Option<AxumWsMessage> {
    match msg {
        TungMessage::Text(text) => Some(AxumWsMessage::Text(text.as_str().into())),
        TungMessage::Binary(bytes) => Some(AxumWsMessage::Binary(bytes)),
        TungMessage::Ping(bytes) => Some(AxumWsMessage::Ping(bytes)),
        TungMessage::Pong(bytes) => Some(AxumWsMessage::Pong(bytes)),
        TungMessage::Close(frame) => {
            let mapped = frame.map(|f| CloseFrame {
                code: f.code.into(),
                reason: f.reason.as_str().into(),
            });
            Some(AxumWsMessage::Close(mapped))
        }
        TungMessage::Frame(_) => None,
    }
}

fn is_hop_by_hop(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailers"
            | "transfer-encoding"
            | "upgrade"
    )
}

fn is_cors_header(name: &HeaderName) -> bool {
    name.as_str().starts_with("access-control-")
}

fn apply_cors(headers: &mut HeaderMap, origin: Option<&str>, req_headers: Option<&str>) {
    let allow_origin = origin.filter(|o| is_trusted_local_origin(o)).unwrap_or("*");
    if let Ok(val) = HeaderValue::from_str(allow_origin) {
        headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, val);
    }
    if allow_origin != "*" {
        headers.insert(
            ACCESS_CONTROL_ALLOW_CREDENTIALS,
            HeaderValue::from_static("true"),
        );
    }
    headers.insert(
        ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, OPTIONS, HEAD"),
    );
    let allow_headers = req_headers.unwrap_or("*");
    if let Ok(val) = HeaderValue::from_str(allow_headers) {
        headers.insert(ACCESS_CONTROL_ALLOW_HEADERS, val);
    }
}

fn is_trusted_local_origin(origin: &str) -> bool {
    origin == "tauri://localhost"
        || origin == "http://tauri.localhost"
        || origin == "https://tauri.localhost"
        || origin.starts_with("http://127.0.0.1:")
        || origin.starts_with("http://localhost:")
}

fn record_set_cookies(headers: &HeaderMap, jar: &Arc<RwLock<HashMap<String, String>>>) {
    let Ok(mut map) = jar.write() else {
        return;
    };
    for val in headers.get_all(SET_COOKIE) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        let mut parts = raw.split(';');
        let pair = parts.next().unwrap_or("").trim();
        let cleared = parts.any(|attr| {
            attr.trim()
                .strip_prefix("Max-Age=")
                .or_else(|| attr.trim().strip_prefix("max-age="))
                .is_some_and(|v| v.trim() == "0")
        });
        if let Some((name, value)) = pair.split_once('=') {
            let name = name.trim();
            let value = value.trim();
            if !name.is_empty() {
                if cleared || value.is_empty() {
                    map.remove(name);
                } else {
                    map.insert(name.to_owned(), value.to_owned());
                }
            }
        }
    }
}

fn merge_cookie_header(incoming: &str, jar: &Arc<RwLock<HashMap<String, String>>>) -> String {
    let mut merged: HashMap<String, String> = HashMap::new();
    for part in incoming.split(';') {
        let part = part.trim();
        if let Some((name, value)) = part.split_once('=') {
            let name = name.trim();
            // Never leak another port's `vscode-*` auth cookies from WKWebView's shared
            // `127.0.0.1` cookie store into this proxy; each proxy owns its own jar.
            if !name.is_empty() && !name.to_ascii_lowercase().starts_with("vscode-") {
                merged.insert(name.to_owned(), value.trim().to_owned());
            }
        }
    }
    if let Ok(guard) = jar.read() {
        for (k, v) in guard.iter() {
            merged.insert(k.clone(), v.clone());
        }
    }
    let mut pairs: Vec<String> = merged
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    pairs.sort();
    pairs.join("; ")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn cookie_jar_isolates_vscode_cookies_across_ports() {
        let jar = Arc::new(RwLock::new(HashMap::new()));

        // Before this proxy receives its own Set-Cookie, WKWebView's shared 127.0.0.1
        // vscode-* cookies from another port must not leak upstream.
        let initial = merge_cookie_header(
            "vscode-tkn=other-port; vscode-cli-secret-half=other-half; theme=dark",
            &jar,
        );
        assert_eq!(initial, "theme=dark");

        // Once this proxy's upstream responds with Set-Cookie, all cookies are preserved.
        let mut resp_headers = HeaderMap::new();
        resp_headers.append(
            SET_COOKIE,
            HeaderValue::from_static("vscode-tkn=local-tkn; Path=/; SameSite=Lax"),
        );
        resp_headers.append(
            SET_COOKIE,
            HeaderValue::from_static("vscode-cli-secret-half=secret-half-123; Path=/; HttpOnly"),
        );
        resp_headers.append(
            SET_COOKIE,
            HeaderValue::from_static("vscode-secret-key-path=/_vscode-cli/mint-key; Path=/"),
        );
        record_set_cookies(&resp_headers, &jar);

        let merged = merge_cookie_header(
            "vscode-tkn=other-port; vscode-cli-secret-half=other-half; theme=dark",
            &jar,
        );
        assert_eq!(
            merged,
            "theme=dark; vscode-cli-secret-half=secret-half-123; vscode-secret-key-path=/_vscode-cli/mint-key; vscode-tkn=local-tkn"
        );
    }

    #[tokio::test]
    async fn strangler_fig_proxy_serves_rust_routes_with_cors_and_options_preflight() {
        let engine = pigu_server::PiguServerState::stateless(
            pigu_server::PiguServerConfig::for_strangler_fig(),
        );
        let routes = pigu_server::build_strangler_router(engine);
        let mut proxy = spawn_loopback_proxy_with_routes(
            ProxyConfig {
                upstream_origin: String::new(),
                authorization: None,
                isolate_cookies: false,
                html_patcher: None,
                enable_cors: true,
                preserve_host: false,
                preferred_port: None,
            },
            Some(routes),
        )
        .await
        .unwrap();

        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // 1. OPTIONS preflight on a Rust Strangler-Fig route must succeed with 204 + CORS headers.
        let preflight = client
            .request(
                reqwest::Method::OPTIONS,
                format!("{}/api/rpc/opencode.memory/upsert", proxy.origin),
            )
            .header("Origin", "tauri://localhost")
            .header("Access-Control-Request-Headers", "content-type")
            .send()
            .await
            .unwrap();
        assert_eq!(preflight.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            preflight
                .headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some("tauri://localhost")
        );

        // 2. GET /api/pigu/health hits Rust directly with CORS headers even when upstream is empty.
        let health = client
            .get(format!("{}/api/pigu/health", proxy.origin))
            .header("Origin", "tauri://localhost")
            .send()
            .await
            .unwrap();
        assert_eq!(health.status(), StatusCode::OK);
        assert_eq!(
            health
                .headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some("tauri://localhost")
        );
        let body: serde_json::Value = health.json().await.unwrap();
        assert_eq!(body["engine"], "pigu-rust");

        // 3. Unmigrated route falls through to proxy fallback (503 since upstream is empty).
        let unmigrated = client
            .get(format!("{}/api/session", proxy.origin))
            .send()
            .await
            .unwrap();
        assert_eq!(unmigrated.status(), StatusCode::SERVICE_UNAVAILABLE);

        proxy.stop();
    }
}
