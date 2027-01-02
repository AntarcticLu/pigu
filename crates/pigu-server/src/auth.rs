//! Optional Basic authentication and CORS middleware for standalone `pigu serve`.

use axum::extract::{Request, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_CREDENTIALS, ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS,
    ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_MAX_AGE, ACCESS_CONTROL_REQUEST_HEADERS,
    AUTHORIZATION, ORIGIN, VARY, WWW_AUTHENTICATE,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use pigu_schema::api::ApiErrorBody;

use crate::error::ApiError;
use crate::state::PiguServerState;

/// Applies CORS headers for trusted local/desktop/configured origins and answers `OPTIONS`
/// preflight requests before authentication so browser and `WebView` clients can connect.
pub async fn cors_middleware(
    State(state): State<PiguServerState>,
    req: Request,
    next: Next,
) -> Response {
    let origin = req
        .headers()
        .get(ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let req_headers = req
        .headers()
        .get(ACCESS_CONTROL_REQUEST_HEADERS)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let allowed = origin
        .as_deref()
        .filter(|o| is_allowed_cors_origin(o, &state.config().cors_origins));

    if req.method() == Method::OPTIONS {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        if let Some(allowed_origin) = allowed {
            apply_cors_headers(resp.headers_mut(), allowed_origin, req_headers.as_deref());
        }
        return resp;
    }

    let mut resp = next.run(req).await;
    if resp.status() != StatusCode::SWITCHING_PROTOCOLS
        && let Some(allowed_origin) = allowed
    {
        apply_cors_headers(resp.headers_mut(), allowed_origin, req_headers.as_deref());
    }
    resp
}

fn apply_cors_headers(headers: &mut HeaderMap, origin: &str, req_headers: Option<&str>) {
    if let Ok(val) = HeaderValue::from_str(origin) {
        headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, val);
    }
    headers.append(VARY, HeaderValue::from_static("Origin"));
    headers.insert(
        ACCESS_CONTROL_ALLOW_CREDENTIALS,
        HeaderValue::from_static("true"),
    );
    headers.insert(
        ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, OPTIONS, HEAD"),
    );
    let allow_headers = req_headers.filter(|h| !h.trim().is_empty()).unwrap_or(
        "authorization, content-type, x-opencode-directory, x-pigu-directory, last-event-id",
    );
    if let Ok(val) = HeaderValue::from_str(allow_headers) {
        headers.insert(ACCESS_CONTROL_ALLOW_HEADERS, val);
    }
    headers.insert(ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("86400"));
}

/// Returns `true` when `origin` matches Pigu's allowed loopback, desktop shell, or custom origins.
#[must_use]
pub fn is_allowed_cors_origin(origin: &str, extra_origins: &[String]) -> bool {
    if is_loopback_http_origin(origin)
        || origin.starts_with("oc://renderer")
        || origin == "tauri://localhost"
        || origin == "http://tauri.localhost"
        || origin == "https://tauri.localhost"
        || is_opencode_https_origin(origin)
    {
        return true;
    }
    extra_origins.iter().any(|allowed| allowed == origin)
}

fn is_loopback_http_origin(origin: &str) -> bool {
    if origin == "http://localhost" || origin == "http://127.0.0.1" || origin == "http://[::1]" {
        return true;
    }
    for prefix in ["http://localhost:", "http://127.0.0.1:", "http://[::1]:"] {
        if let Some(port) = origin.strip_prefix(prefix) {
            return !port.is_empty() && port.parse::<u16>().is_ok();
        }
    }
    false
}

fn is_opencode_https_origin(origin: &str) -> bool {
    let Some(host) = origin.strip_prefix("https://") else {
        return false;
    };
    if host == "opencode.ai" {
        return true;
    }
    let Some(sub) = host.strip_suffix(".opencode.ai") else {
        return false;
    };
    !sub.is_empty()
        && sub.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// Enforces HTTP Basic Auth when `state.config().password` is configured.
/// Allows `/global/health` and single-use `?ticket=` PTY WebSocket upgrades through.
pub async fn basic_auth_middleware(
    State(state): State<PiguServerState>,
    req: Request,
    next: Next,
) -> Response {
    let Some(expected_pw) = state.config().password.as_deref() else {
        return next.run(req).await;
    };

    let path = req.uri().path();
    if path == "/global/health" || path == "/api/pigu/health" {
        return next.run(req).await;
    }

    if is_pty_ticket_upgrade(path, req.uri().query()) {
        return next.run(req).await;
    }

    let authorized = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Basic "))
        .and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok())
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|creds| creds.split_once(':').map(|(_, pw)| pw.to_owned()))
        .is_some_and(|pw| pw == expected_pw);

    if authorized {
        return next.run(req).await;
    }

    let mut resp = ApiError::new(
        StatusCode::UNAUTHORIZED,
        ApiErrorBody::UnauthorizedError {
            message: "Authentication required".into(),
        },
    )
    .into_response();
    resp.headers_mut().insert(
        WWW_AUTHENTICATE,
        HeaderValue::from_static("Basic realm=\"Pigu\""),
    );
    resp
}

fn is_pty_ticket_upgrade(path: &str, query: Option<&str>) -> bool {
    let is_connect = (path.starts_with("/api/pty/") && path.ends_with("/connect"))
        || (path.starts_with("/api/experimental/persistent-pty/") && path.ends_with("/connect"));
    if !is_connect {
        return false;
    }
    query.is_some_and(|q| {
        url::form_urlencoded::parse(q.as_bytes()).any(|(k, v)| k == "ticket" && !v.is_empty())
    })
}
