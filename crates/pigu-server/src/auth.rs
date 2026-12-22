//! Optional Basic authentication middleware for standalone `pigu serve`.

use axum::extract::{Request, State};
use axum::http::header::{AUTHORIZATION, WWW_AUTHENTICATE};
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use pigu_schema::api::ApiErrorBody;

use crate::error::ApiError;
use crate::state::PiguServerState;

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
