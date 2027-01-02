//! Axum route handlers for Phase 1 Pigu backend endpoints.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::ws::{CloseFrame, Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Request, State};
use axum::http::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG,
    IF_MODIFIED_SINCE, IF_NONE_MATCH, IF_RANGE, LAST_MODIFIED, RANGE,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use pigu_db::{PiguPaths, ProjectUpsert};
use pigu_pty::fs::{
    create_directory, find_entries, list_directory, remove_entry, rename_entry,
    resolve_confined_file, resolve_location_root, write_file,
};
use pigu_pty::git::{
    DiffOptions, find_git_root, init_repo, vcs_base, vcs_branches, vcs_diff, vcs_info, vcs_status,
    worktree_create, worktree_list, worktree_remove,
};
use pigu_pty::pty::PtyStreamEvent;
use pigu_pty::skill::discover_skills;
use pigu_schema::api::{
    ApiErrorBody, HealthResponse, LocationResponse, RpcCallInput, RpcCallOutput,
    ServerCapabilities, ServerInfo, ServerPaths,
};
use pigu_schema::event::event_types;
use pigu_schema::fs::{FsEntryType, FsFindInput};
use pigu_schema::memory::{
    MemoryImportExternalInput, MemoryRemoveInput, MemorySaveExternalInput, MemorySnapshotInput,
    MemoryToggleInput, MemoryUpsertInput,
};
use pigu_schema::project::ProjectUpdateInput;
use pigu_schema::pty::{
    DataResponse, PersistentPtyCreateInput, PersistentPtyUpdateInput, PtyCreateInput, PtySize,
    PtyUpdateInput,
};
use pigu_schema::vcs::{VcsMode, VcsUntracked};
use pigu_schema::worktree::{
    WorktreeCreateInput, WorktreeInfo, WorktreeRefreshInput, WorktreeRemoveInput,
};
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use tracing::{debug, info};
use uuid::Uuid;

use crate::error::ApiError;
use crate::state::PiguServerState;

type HandlerResult<T> = Result<T, ApiError>;

// ---------------------------------------------------------------------------
// Query & Location Extraction Helpers
// ---------------------------------------------------------------------------

fn parse_query_map(uri: &Uri) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Some(q) = uri.query() {
        for (k, v) in url::form_urlencoded::parse(q.as_bytes()) {
            map.insert(k.into_owned(), v.into_owned());
        }
    }
    map
}

fn resolve_request_directory(state: &PiguServerState, uri: &Uri, headers: &HeaderMap) -> PathBuf {
    let query = parse_query_map(uri);
    if let Some(dir) = query
        .get("location[directory]")
        .filter(|d| !d.trim().is_empty())
    {
        return PathBuf::from(pigu_pty::fs::strip_windows_verbatim_str(dir.trim()));
    }
    for header_name in ["x-pigu-directory", "x-opencode-directory"] {
        if let Some(raw) = headers.get(header_name).and_then(|v| v.to_str().ok())
            && !raw.trim().is_empty()
        {
            let decoded = percent_decode_lossy(raw.trim());
            return PathBuf::from(pigu_pty::fs::strip_windows_verbatim_str(&decoded));
        }
    }
    state.config().default_directory.clone()
}

fn percent_decode_lossy(raw: &str) -> String {
    let mut bytes = Vec::with_capacity(raw.len());
    let raw_bytes = raw.as_bytes();
    let mut i = 0;
    while i < raw_bytes.len() {
        if raw_bytes[i] == b'%'
            && i + 2 < raw_bytes.len()
            && let (Some(h), Some(l)) = (hex_val(raw_bytes[i + 1]), hex_val(raw_bytes[i + 2]))
        {
            bytes.push((h << 4) | l);
            i += 3;
            continue;
        }
        bytes.push(raw_bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn has_valid_ticket_header(headers: &HeaderMap) -> bool {
    headers
        .get("x-pigu-ticket")
        .or_else(|| headers.get("x-opencode-ticket"))
        .and_then(|v| v.to_str().ok())
        == Some("1")
}

// ---------------------------------------------------------------------------
// Health & Server Info
// ---------------------------------------------------------------------------

/// `GET /global/health` and `GET /api/pigu/health`
pub async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        healthy: true,
        version: env!("CARGO_PKG_VERSION").to_owned(),
        engine: "pigu-rust".to_owned(),
    })
}

/// `GET /api/info`
pub async fn server_info(State(state): State<PiguServerState>) -> Json<ServerInfo> {
    let hostname = std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty());
    Json(ServerInfo {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        pid: std::process::id(),
        hostname,
        urls: state.config().advertised_urls.clone(),
        paths: ServerPaths {
            tmp: std::env::temp_dir().display().to_string(),
        },
        capabilities: Some(ServerCapabilities {
            persistent_pty: Some(true),
        }),
    })
}

/// `GET /api/location`
pub async fn location_get(
    State(state): State<PiguServerState>,
    uri: Uri,
    headers: HeaderMap,
) -> HandlerResult<Json<Value>> {
    let dir = resolve_request_directory(&state, &uri, &headers);
    let canonical = tokio::task::spawn_blocking(move || resolve_location_root(&dir))
        .await
        .map_err(|e| ApiError::unavailable("pigu-fs", e.to_string()))??;
    let dir_str = canonical.display().to_string();
    let project_root = find_git_root(&canonical)
        .unwrap_or_else(|| canonical.clone())
        .display()
        .to_string();
    let project_id = state
        .db()
        .and_then(|db| db.find_project_by_directory(&project_root).ok().flatten())
        .map_or_else(|| "global".to_owned(), |p| p.id);

    Ok(Json(json!({
        "directory": dir_str,
        "project": {
            "id": project_id,
            "directory": project_root,
            "canonical": project_root,
        }
    })))
}

// ---------------------------------------------------------------------------
// Filesystem Routes
// ---------------------------------------------------------------------------

/// `GET /api/fs/list`
pub async fn fs_list(
    State(state): State<PiguServerState>,
    uri: Uri,
    headers: HeaderMap,
) -> HandlerResult<Json<LocationResponse<Vec<pigu_schema::fs::FsEntry>>>> {
    let dir = resolve_request_directory(&state, &uri, &headers);
    let query = parse_query_map(&uri);
    let sub_path = query.get("path").cloned();
    let dir_display = dir.display().to_string();

    let entries = tokio::task::spawn_blocking(move || list_directory(&dir, sub_path.as_deref()))
        .await
        .map_err(|e| ApiError::unavailable("pigu-fs", e.to_string()))??;

    debug!(directory = %dir_display, count = entries.len(), "pigu_server served fs.list");
    Ok(Json(LocationResponse::new(dir_display, entries)))
}

/// `GET /api/fs/find`
pub async fn fs_find(
    State(state): State<PiguServerState>,
    uri: Uri,
    headers: HeaderMap,
) -> HandlerResult<Json<LocationResponse<Vec<pigu_schema::fs::FsEntry>>>> {
    let dir = resolve_request_directory(&state, &uri, &headers);
    let query = parse_query_map(&uri);
    let dir_display = dir.display().to_string();

    let kind = match query.get("type").map(String::as_str) {
        Some("file") => Some(FsEntryType::File),
        Some("directory") => Some(FsEntryType::Directory),
        _ => None,
    };
    let limit = query.get("limit").and_then(|raw| raw.parse::<usize>().ok());
    let input = FsFindInput {
        query: query.get("query").cloned().unwrap_or_default(),
        kind,
        limit,
    };

    let entries = tokio::task::spawn_blocking(move || find_entries(&dir, &input))
        .await
        .map_err(|e| ApiError::unavailable("pigu-fs", e.to_string()))??;

    debug!(directory = %dir_display, count = entries.len(), "pigu_server served fs.find");
    Ok(Json(LocationResponse::new(dir_display, entries)))
}

/// `POST /api/experimental/fs/write`
pub async fn fs_write(
    State(state): State<PiguServerState>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> HandlerResult<Json<LocationResponse<pigu_schema::fs::FsWriteResult>>> {
    let dir = resolve_request_directory(&state, &uri, &headers);
    let query = parse_query_map(&uri);
    let Some(target_path) = query.get("path").cloned() else {
        return Err(ApiError::invalid_request(
            "Missing path query parameter",
            Some("path"),
        ));
    };
    let dir_display = dir.display().to_string();

    let result = tokio::task::spawn_blocking(move || write_file(&dir, &target_path, &body))
        .await
        .map_err(|e| ApiError::unavailable("pigu-fs", e.to_string()))??;

    Ok(Json(LocationResponse::new(dir_display, result)))
}

/// `POST /api/experimental/fs/mkdir`
pub async fn fs_mkdir(
    State(state): State<PiguServerState>,
    uri: Uri,
    headers: HeaderMap,
) -> HandlerResult<Json<LocationResponse<pigu_schema::fs::FsWriteResult>>> {
    let dir = resolve_request_directory(&state, &uri, &headers);
    let query = parse_query_map(&uri);
    let Some(target_path) = query.get("path").cloned() else {
        return Err(ApiError::invalid_request(
            "Missing path query parameter",
            Some("path"),
        ));
    };
    let dir_display = dir.display().to_string();

    let result = tokio::task::spawn_blocking(move || create_directory(&dir, &target_path))
        .await
        .map_err(|e| ApiError::unavailable("pigu-fs", e.to_string()))??;

    debug!(directory = %dir_display, path = %result.path, "pigu_server served fs.mkdir");
    Ok(Json(LocationResponse::new(dir_display, result)))
}

/// `DELETE /api/experimental/fs/remove`
pub async fn fs_remove(
    State(state): State<PiguServerState>,
    uri: Uri,
    headers: HeaderMap,
) -> HandlerResult<Json<LocationResponse<pigu_schema::fs::FsWriteResult>>> {
    let dir = resolve_request_directory(&state, &uri, &headers);
    let query = parse_query_map(&uri);
    let Some(target_path) = query.get("path").cloned() else {
        return Err(ApiError::invalid_request(
            "Missing path query parameter",
            Some("path"),
        ));
    };
    let dir_display = dir.display().to_string();

    let result = tokio::task::spawn_blocking(move || remove_entry(&dir, &target_path))
        .await
        .map_err(|e| ApiError::unavailable("pigu-fs", e.to_string()))??;

    debug!(directory = %dir_display, path = %result.path, "pigu_server served fs.remove");
    Ok(Json(LocationResponse::new(dir_display, result)))
}

/// `POST /api/experimental/fs/rename`
pub async fn fs_rename(
    State(state): State<PiguServerState>,
    uri: Uri,
    headers: HeaderMap,
) -> HandlerResult<Json<LocationResponse<pigu_schema::fs::FsWriteResult>>> {
    let dir = resolve_request_directory(&state, &uri, &headers);
    let query = parse_query_map(&uri);
    let Some(from_path) = query.get("from").cloned() else {
        return Err(ApiError::invalid_request(
            "Missing from query parameter",
            Some("from"),
        ));
    };
    let Some(to_path) = query.get("to").cloned() else {
        return Err(ApiError::invalid_request(
            "Missing to query parameter",
            Some("to"),
        ));
    };
    let dir_display = dir.display().to_string();

    let result = tokio::task::spawn_blocking(move || rename_entry(&dir, &from_path, &to_path))
        .await
        .map_err(|e| ApiError::unavailable("pigu-fs", e.to_string()))??;

    debug!(directory = %dir_display, path = %result.path, "pigu_server served fs.rename");
    Ok(Json(LocationResponse::new(dir_display, result)))
}

/// `POST /api/experimental/fs/watch` and `DELETE /api/experimental/fs/watch`.
/// Acknowledges file-watch registrations without falling back to an unavailable legacy proxy.
pub async fn fs_watch_noop() -> StatusCode {
    StatusCode::NO_CONTENT
}

/// Request payload for `POST /api/experimental/notebook/execute`.
#[derive(Debug, serde::Deserialize)]
pub struct NotebookExecuteRequest {
    /// Workspace-relative path of the `.ipynb` notebook file.
    pub path: String,
    /// Source code to execute in the notebook's persistent Python kernel.
    pub code: String,
    /// Optional explicit Python interpreter path.
    #[serde(default)]
    pub python_path: Option<String>,
}

/// Request payload for `POST /api/experimental/notebook/interrupt`, `restart`, and `DELETE kernel`.
#[derive(Debug, serde::Deserialize)]
pub struct NotebookKernelTargetRequest {
    /// Workspace-relative path of the `.ipynb` notebook file.
    pub path: String,
    /// Optional explicit Python interpreter path (used by `restart`).
    #[serde(default)]
    pub python_path: Option<String>,
}

/// `GET /api/experimental/notebook/kernels`
pub async fn notebook_kernels(
    State(state): State<PiguServerState>,
    uri: Uri,
    headers: HeaderMap,
) -> HandlerResult<Json<serde_json::Value>> {
    let dir = resolve_request_directory(&state, &uri, &headers);
    let query = parse_query_map(&uri);
    let notebook_path = query.get("path").cloned().unwrap_or_default();
    let kernel = if notebook_path.is_empty() {
        None
    } else {
        Some(state.notebooks().status(&dir, &notebook_path))
    };
    let dir_clone = dir.clone();
    let interpreters = tokio::task::spawn_blocking(move || {
        crate::notebook::discover_python_interpreters(&dir_clone)
    })
    .await
    .map_err(|err| ApiError::unavailable("notebook-kernel", err.to_string()))?;

    Ok(Json(serde_json::json!({
        "interpreters": interpreters,
        "kernel": kernel,
    })))
}

/// `POST /api/experimental/notebook/execute`
pub async fn notebook_execute(
    State(state): State<PiguServerState>,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<NotebookExecuteRequest>,
) -> HandlerResult<Json<crate::notebook::NotebookExecuteResult>> {
    let dir = resolve_request_directory(&state, &uri, &headers);
    if body.path.trim().is_empty() {
        return Err(ApiError::invalid_request(
            "Missing notebook path",
            Some("path"),
        ));
    }
    let result = state
        .notebooks()
        .execute(&dir, &body.path, &body.code, body.python_path.as_deref())
        .await?;
    Ok(Json(result))
}

/// `POST /api/experimental/notebook/interrupt`
pub async fn notebook_interrupt(
    State(state): State<PiguServerState>,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<NotebookKernelTargetRequest>,
) -> HandlerResult<Json<serde_json::Value>> {
    let dir = resolve_request_directory(&state, &uri, &headers);
    let interrupted = state.notebooks().interrupt(&dir, &body.path);
    Ok(Json(serde_json::json!({ "interrupted": interrupted })))
}

/// `POST /api/experimental/notebook/restart`
pub async fn notebook_restart(
    State(state): State<PiguServerState>,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<NotebookKernelTargetRequest>,
) -> HandlerResult<Json<crate::notebook::NotebookKernelStatus>> {
    let dir = resolve_request_directory(&state, &uri, &headers);
    if body.path.trim().is_empty() {
        return Err(ApiError::invalid_request(
            "Missing notebook path",
            Some("path"),
        ));
    }
    let status = state
        .notebooks()
        .restart(&dir, &body.path, body.python_path.as_deref())
        .await?;
    Ok(Json(status))
}

/// `DELETE /api/experimental/notebook/kernel`
pub async fn notebook_shutdown(
    State(state): State<PiguServerState>,
    uri: Uri,
    headers: HeaderMap,
) -> HandlerResult<StatusCode> {
    let dir = resolve_request_directory(&state, &uri, &headers);
    let query = parse_query_map(&uri);
    if let Some(path) = query.get("path").filter(|p| !p.trim().is_empty()) {
        state.notebooks().shutdown_kernel(&dir, path).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/fs/read/{*path}` with `ETag`, Last-Modified, 304, and single-range HTTP Range support.
pub async fn fs_read(
    State(state): State<PiguServerState>,
    req: Request,
) -> HandlerResult<Response> {
    let uri = req.uri().clone();
    let headers = req.headers().clone();
    let method = req.method().clone();
    let raw_suffix = uri.path().strip_prefix("/api/fs/read/").unwrap_or("");
    let rel_path = percent_decode_lossy(raw_suffix);
    let dir = resolve_request_directory(&state, &uri, &headers);

    let resolved = tokio::task::spawn_blocking(move || resolve_confined_file(&dir, &rel_path))
        .await
        .map_err(|e| ApiError::unavailable("pigu-fs", e.to_string()))??;

    let mtime_ms = resolved
        .mtime
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0_u128, |d| d.as_millis());
    let etag = format!("W/\"{:x}-{mtime_ms:x}\"", resolved.size);
    let last_modified = resolved.mtime.map(httpdate::fmt_http_date);

    let mut base_headers = HeaderMap::new();
    base_headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-transform"),
    );
    if let Ok(val) = HeaderValue::from_str(&etag) {
        base_headers.insert(ETAG, val);
    }
    if let Some(lm) = &last_modified
        && let Ok(val) = HeaderValue::from_str(lm)
    {
        base_headers.insert(LAST_MODIFIED, val);
    }

    if is_not_modified(&headers, &etag, resolved.mtime) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        *resp.headers_mut() = base_headers;
        return Ok(resp);
    }

    let range_header = (method == axum::http::Method::GET)
        .then(|| headers.get(RANGE).and_then(|v| v.to_str().ok()))
        .flatten();
    let if_range_ok = matches_if_range(
        headers.get(IF_RANGE).and_then(|v| v.to_str().ok()),
        &etag,
        last_modified.as_deref(),
    );

    let parsed_range = match (range_header, if_range_ok) {
        (Some(hdr), true) => parse_single_range(hdr, resolved.size),
        _ => RangeOutcome::Full,
    };

    if matches!(parsed_range, RangeOutcome::Unsatisfiable) {
        let mut resp = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        resp.headers_mut()
            .insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        if let Ok(val) = HeaderValue::from_str(&format!("bytes */{}", resolved.size)) {
            resp.headers_mut().insert(CONTENT_RANGE, val);
        }
        return Ok(resp);
    }

    let (status, start, len) = match parsed_range {
        RangeOutcome::Full => (StatusCode::OK, 0_u64, resolved.size),
        RangeOutcome::Slice { start, end } => (StatusCode::PARTIAL_CONTENT, start, end - start + 1),
        RangeOutcome::Unsatisfiable => unreachable!(),
    };

    let read_path = resolved.real_path.clone();
    let payload = tokio::task::spawn_blocking(move || read_file_slice(&read_path, start, len))
        .await
        .map_err(|e| ApiError::unavailable("pigu-fs", e.to_string()))??;

    let mut resp = Response::builder().status(status);
    if let Some(h) = resp.headers_mut() {
        *h = base_headers;
        h.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        if let Ok(ct) = HeaderValue::from_str(&resolved.mime) {
            h.insert(CONTENT_TYPE, ct);
        }
        if let Ok(cl) = HeaderValue::from_str(&payload.len().to_string()) {
            h.insert(CONTENT_LENGTH, cl);
        }
        if let RangeOutcome::Slice { start, end } = parsed_range
            && let Ok(cr) = HeaderValue::from_str(&format!("bytes {start}-{end}/{}", resolved.size))
        {
            h.insert(CONTENT_RANGE, cr);
        }
    }

    resp.body(Body::from(payload))
        .map_err(|e| ApiError::unavailable("pigu-fs", e.to_string()))
}

enum RangeOutcome {
    Full,
    Slice { start: u64, end: u64 },
    Unsatisfiable,
}

fn parse_single_range(header: &str, size: u64) -> RangeOutcome {
    let Some(spec) = header
        .trim()
        .strip_prefix("bytes=")
        .or_else(|| header.trim().strip_prefix("BYTES="))
    else {
        return RangeOutcome::Full;
    };
    if spec.contains(',') {
        return RangeOutcome::Full;
    }
    let Some((raw_start, raw_end)) = spec.trim().split_once('-') else {
        return RangeOutcome::Full;
    };
    let s = raw_start.trim();
    let e = raw_end.trim();
    if s.is_empty() && e.is_empty() {
        return RangeOutcome::Full;
    }
    if s.is_empty() {
        let Ok(suffix) = e.parse::<u64>() else {
            return RangeOutcome::Full;
        };
        if suffix == 0 || size == 0 {
            return RangeOutcome::Unsatisfiable;
        }
        return RangeOutcome::Slice {
            start: size.saturating_sub(suffix),
            end: size - 1,
        };
    }
    let Ok(start) = s.parse::<u64>() else {
        return RangeOutcome::Full;
    };
    let end = if e.is_empty() {
        size.saturating_sub(1)
    } else if let Ok(v) = e.parse::<u64>() {
        v
    } else {
        return RangeOutcome::Full;
    };
    if size == 0 || start > end || start >= size {
        return RangeOutcome::Unsatisfiable;
    }
    RangeOutcome::Slice {
        start,
        end: end.min(size - 1),
    }
}

fn strip_weak_etag(tag: &str) -> &str {
    let t = tag.trim();
    t.strip_prefix("W/")
        .or_else(|| t.strip_prefix("w/"))
        .unwrap_or(t)
}

fn is_not_modified(headers: &HeaderMap, etag: &str, mtime: Option<SystemTime>) -> bool {
    if let Some(inm) = headers.get(IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
        let target = strip_weak_etag(etag);
        return inm
            .split(',')
            .any(|tag| tag.trim() == "*" || strip_weak_etag(tag) == target);
    }
    if let Some(ims) = headers.get(IF_MODIFIED_SINCE).and_then(|v| v.to_str().ok())
        && let Ok(ims_time) = httpdate::parse_http_date(ims)
        && let Some(file_mtime) = mtime
    {
        // Truncate sub-second precision to match HTTP-date granularity.
        let file_secs = file_mtime
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let ims_secs = ims_time
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        return file_secs <= ims_secs;
    }
    false
}

fn matches_if_range(if_range: Option<&str>, etag: &str, last_modified: Option<&str>) -> bool {
    let Some(val) = if_range else {
        return true;
    };
    let trimmed = val.trim();
    if trimmed.starts_with('"') || trimmed.starts_with("W/\"") || trimmed.starts_with("w/\"") {
        return strip_weak_etag(trimmed) == strip_weak_etag(etag);
    }
    last_modified.is_some_and(|lm| lm == trimmed)
}

fn read_file_slice(path: &std::path::Path, offset: u64, len: u64) -> Result<Vec<u8>, ApiError> {
    if len == 0 {
        return Ok(Vec::new());
    }
    let mut file =
        std::fs::File::open(path).map_err(|e| ApiError::unavailable("pigu-fs", e.to_string()))?;
    if offset > 0 {
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| ApiError::unavailable("pigu-fs", e.to_string()))?;
    }
    let cap = usize::try_from(len).unwrap_or(0);
    let mut buf = vec![0_u8; cap];
    let mut total = 0_usize;
    while total < cap {
        let n = file
            .read(&mut buf[total..])
            .map_err(|e| ApiError::unavailable("pigu-fs", e.to_string()))?;
        if n == 0 {
            break;
        }
        total += n;
    }
    buf.truncate(total);
    Ok(buf)
}

// ---------------------------------------------------------------------------
// VCS / Git Routes
// ---------------------------------------------------------------------------

/// `GET /api/vcs`
pub async fn vcs_get(
    State(state): State<PiguServerState>,
    uri: Uri,
    headers: HeaderMap,
) -> HandlerResult<Json<LocationResponse<pigu_schema::vcs::VcsInfo>>> {
    let dir = resolve_request_directory(&state, &uri, &headers);
    let dir_display = dir.display().to_string();
    let info = tokio::task::spawn_blocking(move || {
        resolve_location_root(&dir)?;
        vcs_info(&dir)
    })
    .await
    .map_err(|e| ApiError::unavailable("vcs", e.to_string()))??;
    debug!(directory = %dir_display, provider = ?info.provider, "pigu_server served vcs.get");
    Ok(Json(LocationResponse::new(dir_display, info)))
}

/// `GET /api/vcs/base`
pub async fn vcs_base_handler(
    State(state): State<PiguServerState>,
    uri: Uri,
    headers: HeaderMap,
) -> HandlerResult<Json<LocationResponse<Option<pigu_schema::vcs::VcsBase>>>> {
    let dir = resolve_request_directory(&state, &uri, &headers);
    let dir_display = dir.display().to_string();
    let base = tokio::task::spawn_blocking(move || {
        resolve_location_root(&dir)?;
        vcs_base(&dir)
    })
    .await
    .map_err(|e| ApiError::unavailable("vcs", e.to_string()))??;
    Ok(Json(LocationResponse::new(dir_display, base)))
}

/// `GET /api/vcs/status`
pub async fn vcs_status_handler(
    State(state): State<PiguServerState>,
    uri: Uri,
    headers: HeaderMap,
) -> HandlerResult<Json<LocationResponse<Vec<pigu_schema::vcs::VcsFileStatus>>>> {
    let dir = resolve_request_directory(&state, &uri, &headers);
    let dir_display = dir.display().to_string();
    let rows = tokio::task::spawn_blocking(move || {
        resolve_location_root(&dir)?;
        vcs_status(&dir)
    })
    .await
    .map_err(|e| ApiError::unavailable("vcs", e.to_string()))??;
    debug!(directory = %dir_display, count = rows.len(), "pigu_server served vcs.status");
    Ok(Json(LocationResponse::new(dir_display, rows)))
}

/// `GET /api/vcs/branch`
pub async fn vcs_branches_handler(
    State(state): State<PiguServerState>,
    uri: Uri,
    headers: HeaderMap,
) -> HandlerResult<Json<LocationResponse<Vec<String>>>> {
    let dir = resolve_request_directory(&state, &uri, &headers);
    let query = parse_query_map(&uri);
    let search = query.get("search").cloned();
    let limit = query.get("limit").and_then(|s| s.parse::<usize>().ok());
    let dir_display = dir.display().to_string();

    let branches = tokio::task::spawn_blocking(move || {
        resolve_location_root(&dir)?;
        vcs_branches(&dir, search.as_deref(), limit)
    })
    .await
    .map_err(|e| ApiError::unavailable("vcs", e.to_string()))??;
    Ok(Json(LocationResponse::new(dir_display, branches)))
}

/// `GET /api/vcs/diff`
pub async fn vcs_diff_handler(
    State(state): State<PiguServerState>,
    uri: Uri,
    headers: HeaderMap,
) -> HandlerResult<Json<LocationResponse<Vec<pigu_schema::vcs::FileDiffInfo>>>> {
    let dir = resolve_request_directory(&state, &uri, &headers);
    let query = parse_query_map(&uri);
    let dir_display = dir.display().to_string();

    let mode = match query.get("mode").map(String::as_str) {
        Some("working") | None => VcsMode::Working,
        Some("branch") => VcsMode::Branch,
        Some("committed") => VcsMode::Committed,
        Some(other) => {
            return Err(ApiError::invalid_request(
                format!("Invalid diff mode: {other}"),
                Some("mode"),
            ));
        }
    };
    let untracked = match query.get("untracked").map(String::as_str) {
        Some("folders") => Some(VcsUntracked::Folders),
        Some("files") => Some(VcsUntracked::Files),
        _ => None,
    };
    let options = DiffOptions {
        base: query.get("base").cloned().filter(|b| !b.is_empty()),
        context: query.get("context").and_then(|c| c.parse::<u32>().ok()),
        untracked,
    };

    let diffs = tokio::task::spawn_blocking(move || {
        resolve_location_root(&dir)?;
        vcs_diff(&dir, mode, &options)
    })
    .await
    .map_err(|e| ApiError::unavailable("vcs", e.to_string()))??;
    debug!(directory = %dir_display, files = diffs.len(), "pigu_server served vcs.diff");
    Ok(Json(LocationResponse::new(dir_display, diffs)))
}

/// `POST /api/vcs/init`
pub async fn vcs_init_handler(
    State(state): State<PiguServerState>,
    uri: Uri,
    headers: HeaderMap,
) -> HandlerResult<StatusCode> {
    let dir = resolve_request_directory(&state, &uri, &headers);
    let query = parse_query_map(&uri);
    let provider = query.get("provider").map_or("git", String::as_str);
    if provider != "git" {
        return Err(ApiError::invalid_request(
            "Unknown VCS provider",
            Some("provider"),
        ));
    }
    let dir_clone = dir.clone();
    tokio::task::spawn_blocking(move || init_repo(&dir_clone))
        .await
        .map_err(|e| ApiError::unavailable("git", e.to_string()))??;
    if let Some(db) = state.db().cloned() {
        let canonical = pigu_pty::fs::canonicalize_clean(&dir)
            .unwrap_or(dir)
            .display()
            .to_string();
        let dir_for_db = canonical.clone();
        if let Ok(Ok(project)) = tokio::task::spawn_blocking(move || {
            let root = find_git_root(std::path::Path::new(&dir_for_db))
                .map_or_else(|| dir_for_db.clone(), |p| p.display().to_string());
            let name = std::path::Path::new(&root)
                .file_name()
                .and_then(|n| n.to_str())
                .map(ToOwned::to_owned);
            db.upsert_project(&ProjectUpsert {
                id: root.clone(),
                canonical: root,
                vcs: Some("git".to_owned()),
                name,
            })
        })
        .await
            && let Some(engine) = state.engine()
            && let Ok(payload) = serde_json::to_value(&project)
        {
            engine
                .bus()
                .publish(event_types::PROJECT_UPDATED, Some(&canonical), payload);
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Skill Discovery Route
// ---------------------------------------------------------------------------

/// `GET /api/skill`
pub async fn skill_list(
    State(state): State<PiguServerState>,
    uri: Uri,
    headers: HeaderMap,
) -> HandlerResult<Json<LocationResponse<Vec<pigu_schema::skill::SkillInfo>>>> {
    let dir = resolve_request_directory(&state, &uri, &headers);
    let dir_display = dir.display().to_string();
    let cfg = state.skill_config().clone();

    let skills = tokio::task::spawn_blocking(move || discover_skills(&dir, &cfg))
        .await
        .map_err(|e| ApiError::unavailable("skill", e.to_string()))??;
    debug!(directory = %dir_display, count = skills.len(), "pigu_server served skill.list");
    Ok(Json(LocationResponse::new(dir_display, skills)))
}

// ---------------------------------------------------------------------------
// Memory RPC Route (`POST /api/rpc/opencode.memory/{method}` & `pigu.memory/{method}`)
// ---------------------------------------------------------------------------

/// Handles all 6 visual Memory RPC methods natively in Rust.
pub async fn memory_rpc(
    State(state): State<PiguServerState>,
    Path(method): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    Json(payload): Json<RpcCallInput>,
) -> HandlerResult<Json<RpcCallOutput>> {
    let dir = resolve_request_directory(&state, &uri, &headers);
    let location_dir = dir.display().to_string();
    let loc_for_event = location_dir.clone();
    let method_for_event = method.clone();
    let input_val = payload.input.unwrap_or_else(|| json!({}));
    let req_namespace = input_val
        .get("namespace")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            state
                .engine()
                .and_then(pigu_core::SessionEngine::default_namespace)
        });
    let store = state.memory().resolve_store(req_namespace.as_deref());

    let output = tokio::task::spawn_blocking(move || -> HandlerResult<Value> {
        match method.as_str() {
            "snapshot" => {
                let parsed: MemorySnapshotInput =
                    serde_json::from_value(input_val).unwrap_or_default();
                let snap = store.snapshot(&location_dir, &parsed)?;
                to_rpc_json(&snap)
            }
            "upsert" => {
                let parsed: MemoryUpsertInput = parse_rpc_input(input_val)?;
                let item = store.upsert(&location_dir, &parsed)?;
                to_rpc_json(&item)
            }
            "toggle" => {
                let parsed: MemoryToggleInput = parse_rpc_input(input_val)?;
                let updated = store.toggle(&parsed)?;
                to_rpc_json(&updated)
            }
            "remove" => {
                let parsed: MemoryRemoveInput = parse_rpc_input(input_val)?;
                let removed = store.remove(&parsed.id)?;
                Ok(Value::Bool(removed))
            }
            "saveExternalFile" => {
                let parsed: MemorySaveExternalInput = parse_rpc_input(input_val)?;
                let saved = store.save_external_file(&parsed)?;
                to_rpc_json(&saved)
            }
            "importExternal" => {
                let parsed: MemoryImportExternalInput = parse_rpc_input(input_val)?;
                let imported = store.import_external(&location_dir, &parsed)?;
                to_rpc_json(&imported)
            }
            other => Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                ApiErrorBody::RpcError {
                    kind: "rpc.method_not_found".into(),
                    message: format!("Unknown memory RPC method: {other}"),
                    data: None,
                },
            )),
        }
    })
    .await
    .map_err(|e| ApiError::unavailable("memory", e.to_string()))??;

    if matches!(
        method_for_event.as_str(),
        "upsert" | "toggle" | "remove" | "saveExternalFile" | "importExternal"
    ) && let Some(engine) = state.engine()
    {
        engine.bus().publish(
            event_types::MEMORY_CHANGED,
            Some(&loc_for_event),
            json!({ "directory": loc_for_event, "method": method_for_event }),
        );
    }

    Ok(Json(RpcCallOutput {
        output: Some(output),
    }))
}

fn parse_rpc_input<T: serde::de::DeserializeOwned>(val: Value) -> HandlerResult<T> {
    serde_json::from_value(val).map_err(|err| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            ApiErrorBody::RpcError {
                kind: "rpc.invalid_input".into(),
                message: err.to_string(),
                data: None,
            },
        )
    })
}

fn to_rpc_json<T: serde::Serialize>(value: &T) -> HandlerResult<Value> {
    serde_json::to_value(value).map_err(|err| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            ApiErrorBody::RpcInternalError {
                kind: "rpc.invalid_output".into(),
                message: err.to_string(),
            },
        )
    })
}

// ---------------------------------------------------------------------------
// Project & Worktree Routes (Standalone / Full DB Mode)
// ---------------------------------------------------------------------------

/// `GET /api/project`
pub async fn project_list(
    State(state): State<PiguServerState>,
    uri: Uri,
) -> HandlerResult<Json<Vec<pigu_schema::project::ProjectInfo>>> {
    let db = require_db(&state)?;
    let query = parse_query_map(&uri);
    let archived = query.get("archived").is_some_and(|v| v == "true");
    let projects = tokio::task::spawn_blocking(move || db.list_projects(archived))
        .await
        .map_err(|e| ApiError::unavailable("pigu-db", e.to_string()))??;
    Ok(Json(projects))
}

/// `PATCH /api/project/{project_id}`
pub async fn project_update(
    State(state): State<PiguServerState>,
    Path(project_id): Path<String>,
    Json(patch): Json<ProjectUpdateInput>,
) -> HandlerResult<Json<pigu_schema::project::ProjectInfo>> {
    let db = require_db(&state)?;
    let id_clone = project_id.clone();
    let updated = tokio::task::spawn_blocking(move || db.update_project(&id_clone, &patch))
        .await
        .map_err(|e| ApiError::unavailable("pigu-db", e.to_string()))??;
    let Some(project) = updated else {
        return Err(ApiError::project_not_found(project_id));
    };
    if let Some(engine) = state.engine()
        && let Ok(payload) = serde_json::to_value(&project)
    {
        engine.bus().publish(
            event_types::PROJECT_UPDATED,
            Some(&project.canonical),
            payload,
        );
    }
    Ok(Json(project))
}

/// `DELETE /api/experimental/project/{project_id}`
pub async fn project_remove(
    State(state): State<PiguServerState>,
    Path(project_id): Path<String>,
) -> HandlerResult<StatusCode> {
    let db = require_db(&state)?;
    let home_dir = state.config().home_dir.clone();
    let db_lookup = db.clone();
    let id_lookup = project_id.clone();
    let (project_opt, project_sessions) = tokio::task::spawn_blocking(move || {
        let project = db_lookup.get_project(&id_lookup)?;
        let sessions = if project.is_some() {
            let (active, _) = db_lookup.list_sessions_full(&pigu_db::SessionListFilter {
                project_id: Some(id_lookup.clone()),
                archived: Some(false),
                limit: 5_000,
                ..pigu_db::SessionListFilter::default()
            })?;
            let (archived, _) = db_lookup.list_sessions_full(&pigu_db::SessionListFilter {
                project_id: Some(id_lookup),
                archived: Some(true),
                limit: 5_000,
                ..pigu_db::SessionListFilter::default()
            })?;
            active.into_iter().chain(archived).collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        Ok::<_, pigu_db::DbError>((project, sessions))
    })
    .await
    .map_err(|e| ApiError::unavailable("pigu-db", e.to_string()))??;

    let Some(project) = project_opt else {
        return Err(ApiError::project_not_found(project_id));
    };

    if let Some(engine) = state.engine() {
        for sess in &project_sessions {
            let _ = engine.interrupt(&sess.id).await;
        }
    }

    // Record external project and session tombstones before deleting from SQLite so background
    // external CLI sync does not resurrect the deleted project 15 seconds later.
    let canonical_for_tombstone = project.canonical.clone();
    let ext_ids_for_tombstone: Vec<String> = project_sessions
        .iter()
        .filter(|s| s.id.starts_with("ses_ext_"))
        .map(|s| s.id.clone())
        .collect();
    let id_clone = project_id.clone();
    let removed = tokio::task::spawn_blocking(move || {
        pigu_pty::external::mark_external_project_deleted(&home_dir, &canonical_for_tombstone);
        for ext_id in &ext_ids_for_tombstone {
            pigu_pty::external::mark_external_session_deleted(&home_dir, ext_id);
        }
        db.remove_project(&id_clone)
    })
    .await
    .map_err(|e| ApiError::unavailable("pigu-db", e.to_string()))??;
    if !removed {
        return Err(ApiError::project_not_found(project_id));
    }

    if let Some(engine) = state.engine() {
        for sess in &project_sessions {
            engine.bus().publish(
                event_types::SESSION_DELETED,
                Some(&sess.location.directory),
                json!({ "sessionID": sess.id }),
            );
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/worktree?projectID=...`
pub async fn worktree_list_handler(
    State(state): State<PiguServerState>,
    uri: Uri,
) -> HandlerResult<Json<Vec<pigu_schema::worktree::WorktreeDirectory>>> {
    let db = require_db(&state)?;
    let query = parse_query_map(&uri);
    let Some(project_id) = query.get("projectID").cloned().filter(|s| !s.is_empty()) else {
        return Err(ApiError::invalid_request(
            "Missing projectID",
            Some("projectID"),
        ));
    };
    let rows = tokio::task::spawn_blocking(move || db.list_worktrees(&project_id))
        .await
        .map_err(|e| ApiError::unavailable("pigu-db", e.to_string()))??;
    Ok(Json(rows))
}

/// `POST /api/worktree`
pub async fn worktree_create_handler(
    State(state): State<PiguServerState>,
    Json(input): Json<WorktreeCreateInput>,
) -> HandlerResult<Json<WorktreeInfo>> {
    let db = require_db(&state)?;
    let data_dir = state.config().memory_data_dir.clone();
    let project_id_for_event = input.project_id.clone();
    let created = tokio::task::spawn_blocking(move || -> HandlerResult<WorktreeInfo> {
        let project = db
            .get_project(&input.project_id)?
            .ok_or_else(|| ApiError::project_not_found(input.project_id.clone()))?;
        let source_dir = PathBuf::from(input.from.as_deref().unwrap_or(&project.canonical));
        let parent_dir = input.directory.map_or_else(
            || {
                let prefix: String = input.project_id.chars().take(6).collect();
                data_dir.join("worktree").join(prefix)
            },
            PathBuf::from,
        );
        std::fs::create_dir_all(&parent_dir)
            .map_err(|e| ApiError::unavailable("worktree", e.to_string()))?;

        let base_name = input
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || format!("wt-{}", &Uuid::new_v4().simple().to_string()[..8]),
                str::to_owned,
            );
        let mut target_dir = parent_dir.join(&base_name);
        let mut suffix = 1_u32;
        while target_dir.exists() {
            suffix += 1;
            if suffix > 10 {
                return Err(ApiError::from(pigu_pty::HostError::Worktree {
                    message: format!(
                        "Worktree destination already exists: {}",
                        target_dir.display()
                    ),
                    force_required: false,
                }));
            }
            target_dir = parent_dir.join(format!("{base_name}-{suffix}"));
        }

        let startup = project.commands.as_ref().and_then(|c| c.start.as_deref());
        let canonical =
            worktree_create(&source_dir, &target_dir, input.branch.as_deref(), startup)?;
        let dir_str = canonical.display().to_string();
        db.upsert_worktree(&input.project_id, &dir_str, Some("git"), true)?;
        Ok(WorktreeInfo { directory: dir_str })
    })
    .await
    .map_err(|e| ApiError::unavailable("worktree", e.to_string()))??;

    if let Some(engine) = state.engine() {
        engine.bus().publish(
            event_types::WORKTREE_UPDATED,
            Some(&created.directory),
            json!({ "projectID": project_id_for_event }),
        );
    }
    Ok(Json(created))
}

/// `DELETE /api/worktree`
pub async fn worktree_remove_handler(
    State(state): State<PiguServerState>,
    Json(input): Json<WorktreeRemoveInput>,
) -> HandlerResult<StatusCode> {
    let db = require_db(&state)?;
    let dir_for_event = input.directory.clone();
    let project_id_for_event = input.project_id.clone();
    tokio::task::spawn_blocking(move || -> HandlerResult<()> {
        if db.get_project(&input.project_id)?.is_none() {
            return Err(ApiError::project_not_found(input.project_id));
        }
        let target = PathBuf::from(pigu_pty::fs::strip_windows_verbatim_str(&input.directory));
        let canonical = pigu_pty::fs::canonicalize_clean(&target).unwrap_or(target);
        worktree_remove(&canonical, input.force)?;
        let _ = db.remove_worktree(&input.project_id, &canonical.display().to_string())?;
        Ok(())
    })
    .await
    .map_err(|e| ApiError::unavailable("worktree", e.to_string()))??;
    if let Some(engine) = state.engine() {
        engine.bus().publish(
            event_types::WORKTREE_UPDATED,
            Some(&dir_for_event),
            json!({ "projectID": project_id_for_event }),
        );
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/worktree/refresh`
pub async fn worktree_refresh_handler(
    State(state): State<PiguServerState>,
    Json(input): Json<WorktreeRefreshInput>,
) -> HandlerResult<StatusCode> {
    let db = require_db(&state)?;
    let project_id_for_event = input.project_id.clone();
    let canonical_dir = tokio::task::spawn_blocking(move || -> HandlerResult<String> {
        let project = db
            .get_project(&input.project_id)?
            .ok_or_else(|| ApiError::project_not_found(input.project_id.clone()))?;
        let canonical = PathBuf::from(&project.canonical);
        if canonical.is_dir()
            && let Ok(entries) = worktree_list(&canonical)
        {
            for entry in entries {
                let strategy = (!entry.is_main).then_some("git");
                let _ = db.upsert_worktree(
                    &input.project_id,
                    &entry.directory.display().to_string(),
                    strategy,
                    false,
                )?;
            }
        }
        for saved in db.list_worktrees(&input.project_id)? {
            if !PathBuf::from(&saved.directory).is_dir() {
                let _ = db.remove_worktree(&input.project_id, &saved.directory)?;
            }
        }
        Ok(project.canonical)
    })
    .await
    .map_err(|e| ApiError::unavailable("worktree", e.to_string()))??;
    if let Some(engine) = state.engine() {
        engine.bus().publish(
            event_types::WORKTREE_UPDATED,
            Some(&canonical_dir),
            json!({ "projectID": project_id_for_event }),
        );
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/pigu/external/sync`
pub async fn external_sync_handler(
    State(state): State<PiguServerState>,
) -> HandlerResult<Json<pigu_schema::session::ExternalSyncReport>> {
    let db = require_db(&state)?;
    let home = state.config().home_dir.clone();
    let legacy_db = PiguPaths::resolve().legacy_db_path;
    let report = tokio::task::spawn_blocking(move || {
        crate::state::run_external_sync_and_repair(&db, &home, legacy_db.as_deref())
    })
    .await
    .map_err(|e| ApiError::unavailable("external-sync", e.to_string()))??;

    info!(
        discovered = report.discovered,
        upserted = report.upserted,
        skipped = report.skipped,
        duration_ms = report.duration_ms,
        "pigu_server completed external session sync"
    );
    Ok(Json(report))
}

fn require_db(state: &PiguServerState) -> HandlerResult<pigu_db::PiguDb> {
    state.db().cloned().ok_or_else(|| {
        ApiError::unavailable("pigu-db", "Database is not attached in stateless mode")
    })
}

// ---------------------------------------------------------------------------
// Location-Scoped PTY Routes (`/api/pty*`)
// ---------------------------------------------------------------------------

/// `GET /api/pty`
pub async fn pty_list(
    State(state): State<PiguServerState>,
    uri: Uri,
    headers: HeaderMap,
) -> Json<LocationResponse<Vec<pigu_schema::pty::PtyInfo>>> {
    let dir = resolve_request_directory(&state, &uri, &headers)
        .display()
        .to_string();
    let items = state.pty().list_location(&dir);
    Json(LocationResponse::new(dir, items))
}

/// `POST /api/pty`
pub async fn pty_create(
    State(state): State<PiguServerState>,
    uri: Uri,
    headers: HeaderMap,
    Json(payload): Json<PtyCreateInput>,
) -> HandlerResult<Json<LocationResponse<pigu_schema::pty::PtyInfo>>> {
    let dir = resolve_request_directory(&state, &uri, &headers)
        .display()
        .to_string();
    let pty = state.pty().clone();
    let dir_clone = dir.clone();
    let info = tokio::task::spawn_blocking(move || pty.create_location(&dir_clone, &payload))
        .await
        .map_err(|e| ApiError::unavailable("pigu-pty", e.to_string()))??;
    Ok(Json(LocationResponse::new(dir, info)))
}

/// `GET /api/pty/{pty_id}`
pub async fn pty_get(
    State(state): State<PiguServerState>,
    Path(pty_id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> HandlerResult<Json<LocationResponse<pigu_schema::pty::PtyInfo>>> {
    let dir = resolve_request_directory(&state, &uri, &headers)
        .display()
        .to_string();
    let info = state.pty().get_basic(&pty_id)?;
    Ok(Json(LocationResponse::new(dir, info)))
}

/// `PUT /api/pty/{pty_id}`
pub async fn pty_update(
    State(state): State<PiguServerState>,
    Path(pty_id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    Json(payload): Json<PtyUpdateInput>,
) -> HandlerResult<Json<LocationResponse<pigu_schema::pty::PtyInfo>>> {
    let dir = resolve_request_directory(&state, &uri, &headers)
        .display()
        .to_string();
    let info = state.pty().update_basic(&pty_id, &payload)?;
    Ok(Json(LocationResponse::new(dir, info)))
}

/// `DELETE /api/pty/{pty_id}`
pub async fn pty_remove(
    State(state): State<PiguServerState>,
    Path(pty_id): Path<String>,
) -> HandlerResult<StatusCode> {
    state.pty().remove(&pty_id)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/pty/{pty_id}/connect-token`
pub async fn pty_connect_token(
    State(state): State<PiguServerState>,
    Path(pty_id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> HandlerResult<Json<LocationResponse<pigu_schema::pty::PtyConnectToken>>> {
    if !has_valid_ticket_header(&headers) {
        return Err(ApiError::forbidden("Invalid PTY connect token request"));
    }
    let dir = resolve_request_directory(&state, &uri, &headers)
        .display()
        .to_string();
    let _ = state.pty().get_basic(&pty_id)?;
    let token = state.tickets().issue(&pty_id, Some(&dir));
    Ok(Json(LocationResponse::new(dir, token)))
}

/// `GET /api/pty/{pty_id}/connect` (WebSocket)
pub async fn pty_connect(
    State(state): State<PiguServerState>,
    Path(pty_id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let dir = resolve_request_directory(&state, &uri, &headers)
        .display()
        .to_string();
    let query = parse_query_map(&uri);
    if let Some(ticket) = query.get("ticket")
        && !state.tickets().consume(ticket, &pty_id, Some(&dir))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if state.pty().get_basic(&pty_id).is_err() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let cursor = query.get("cursor").and_then(|c| c.parse::<i64>().ok());
    let pty = state.pty().clone();
    ws.on_upgrade(move |socket| serve_basic_pty_ws(socket, pty, pty_id, cursor))
}

async fn serve_basic_pty_ws(
    socket: WebSocket,
    pty: pigu_pty::pty::PtyManager,
    pty_id: String,
    cursor: Option<i64>,
) {
    let att_id = Uuid::new_v4().to_string();
    let Ok(mut attachment) = pty.attach(&pty_id, cursor, &att_id, "controller", true) else {
        return;
    };

    let (mut sink, mut stream) = socket.split();

    // Send replay in 64 KiB UTF-8 text chunks followed by 0x00 + {"cursor": end} meta frame.
    for chunk in attachment.replay.chunks(64 * 1024) {
        let text = String::from_utf8_lossy(chunk).into_owned();
        if sink.send(WsMessage::Text(text.into())).await.is_err() {
            return;
        }
    }
    let meta_json = json!({ "cursor": attachment.end_offset }).to_string();
    let mut meta_frame = Vec::with_capacity(meta_json.len() + 1);
    meta_frame.push(0);
    meta_frame.extend_from_slice(meta_json.as_bytes());
    if sink
        .send(WsMessage::Binary(meta_frame.into()))
        .await
        .is_err()
    {
        return;
    }

    let pty_for_in = pty.clone();
    let id_for_in = pty_id.clone();

    let outbound = async move {
        loop {
            match attachment.rx.recv().await {
                Ok(PtyStreamEvent::Output { data, .. }) => {
                    let text = String::from_utf8_lossy(&data).into_owned();
                    if sink.send(WsMessage::Text(text.into())).await.is_err() {
                        break;
                    }
                }
                Ok(PtyStreamEvent::Exited { .. } | PtyStreamEvent::Closed) => {
                    let _ = sink
                        .send(WsMessage::Close(Some(CloseFrame {
                            code: 1000,
                            reason: "".into(),
                        })))
                        .await;
                    break;
                }
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            }
        }
    };

    let inbound = async move {
        while let Some(Ok(msg)) = stream.next().await {
            match msg {
                WsMessage::Text(t) => {
                    let _ = pty_for_in.write_input(&id_for_in, None, None, t.as_bytes());
                }
                WsMessage::Binary(b) => {
                    let _ = pty_for_in.write_input(&id_for_in, None, None, &b);
                }
                WsMessage::Close(_) => break,
                _ => {}
            }
        }
    };

    tokio::select! {
        () = outbound => {}
        () = inbound => {}
    }
}

// ---------------------------------------------------------------------------
// Persistent Session-Scoped PTY Routes (`/api/experimental/persistent-pty*`)
// ---------------------------------------------------------------------------

/// `GET /api/experimental/session/{session_id}/terminal`
pub async fn persistent_pty_list(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
) -> Json<DataResponse<Vec<pigu_schema::pty::PersistentPtyInfo>>> {
    let items = state.pty().list_session(&session_id);
    Json(DataResponse { data: items })
}

/// `POST /api/experimental/session/{session_id}/terminal`
pub async fn persistent_pty_create(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    Json(payload): Json<PersistentPtyCreateInput>,
) -> HandlerResult<Json<DataResponse<pigu_schema::pty::PersistentPtyInfo>>> {
    let fallback_cwd = resolve_request_directory(&state, &uri, &headers)
        .display()
        .to_string();
    let pty = state.pty().clone();
    let info = tokio::task::spawn_blocking(move || {
        pty.create_persistent(&session_id, &fallback_cwd, &payload)
    })
    .await
    .map_err(|e| ApiError::unavailable("pigu-pty", e.to_string()))??;
    debug!(pty_id = %info.id, session_id = %info.session_id, "pigu_server spawned native portable-pty terminal");
    Ok(Json(DataResponse { data: info }))
}

/// `GET /api/experimental/session/{session_id}/terminal/read`
pub async fn persistent_pty_read(
    State(state): State<PiguServerState>,
    Path(session_id): Path<String>,
    uri: Uri,
) -> Json<DataResponse<Option<pigu_schema::pty::PersistentPtyReadResult>>> {
    let query = parse_query_map(&uri);
    let lines = query.get("lines").and_then(|s| s.parse::<usize>().ok());
    let data = state.pty().read_session_terminal(&session_id, lines);
    Json(DataResponse { data })
}

/// `GET /api/experimental/persistent-pty/{pty_id}`
pub async fn persistent_pty_get(
    State(state): State<PiguServerState>,
    Path(pty_id): Path<String>,
) -> HandlerResult<Json<DataResponse<pigu_schema::pty::PersistentPtyInfo>>> {
    let data = state.pty().get_persistent(&pty_id)?;
    Ok(Json(DataResponse { data }))
}

/// `PUT /api/experimental/persistent-pty/{pty_id}`
pub async fn persistent_pty_update(
    State(state): State<PiguServerState>,
    Path(pty_id): Path<String>,
    Json(payload): Json<PersistentPtyUpdateInput>,
) -> HandlerResult<Json<DataResponse<pigu_schema::pty::PersistentPtyInfo>>> {
    let data = state.pty().update_persistent(&pty_id, &payload)?;
    Ok(Json(DataResponse { data }))
}

/// `GET /api/experimental/persistent-pty/{pty_id}/snapshot`
pub async fn persistent_pty_snapshot(
    State(state): State<PiguServerState>,
    Path(pty_id): Path<String>,
) -> HandlerResult<Json<DataResponse<pigu_schema::pty::PersistentPtySnapshot>>> {
    let data = state.pty().snapshot(&pty_id)?;
    Ok(Json(DataResponse { data }))
}

/// `DELETE /api/experimental/persistent-pty/{pty_id}`
pub async fn persistent_pty_remove(
    State(state): State<PiguServerState>,
    Path(pty_id): Path<String>,
) -> HandlerResult<StatusCode> {
    state.pty().remove(&pty_id)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/experimental/persistent-pty/shutdown`
pub async fn persistent_pty_shutdown(State(state): State<PiguServerState>) -> StatusCode {
    state.pty().shutdown_all();
    StatusCode::NO_CONTENT
}

/// `POST /api/experimental/persistent-pty/handoff`
pub async fn persistent_pty_handoff() -> Json<Value> {
    Json(json!({ "handoff": null }))
}

/// `POST /api/experimental/persistent-pty/{pty_id}/connect-token`
pub async fn persistent_pty_connect_token(
    State(state): State<PiguServerState>,
    Path(pty_id): Path<String>,
    headers: HeaderMap,
) -> HandlerResult<Json<DataResponse<pigu_schema::pty::PtyConnectToken>>> {
    if !has_valid_ticket_header(&headers) {
        return Err(ApiError::forbidden(
            "Invalid persistent PTY connect token request",
        ));
    }
    let _ = state.pty().get_persistent(&pty_id)?;
    let token = state.tickets().issue(&pty_id, None);
    Ok(Json(DataResponse { data: token }))
}

/// `GET /api/experimental/persistent-pty/{pty_id}/connect` (WebSocket)
pub async fn persistent_pty_connect(
    State(state): State<PiguServerState>,
    Path(pty_id): Path<String>,
    uri: Uri,
    ws: WebSocketUpgrade,
) -> Response {
    let query = parse_query_map(&uri);
    if let Some(ticket) = query.get("ticket")
        && !state.tickets().consume(ticket, &pty_id, None)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let cursor = match query.get("cursor") {
        Some(raw) => match raw.parse::<i64>() {
            Ok(v) if v >= 0 => v,
            _ => return StatusCode::BAD_REQUEST.into_response(),
        },
        None => 0,
    };
    let role = query
        .get("role")
        .filter(|r| r.as_str() == "observer")
        .map_or("controller", |_| "observer")
        .to_owned();
    let framed_input = query.get("input_protocol").is_some_and(|v| v == "1");
    let takeover = query.get("takeover").is_some_and(|v| v == "true");
    let attachment_id = query
        .get("attachment_id")
        .cloned()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| Uuid::new_v4().to_string());

    let pty = state.pty().clone();
    ws.on_upgrade(move |socket| {
        serve_persistent_pty_ws(
            socket,
            pty,
            pty_id,
            cursor,
            role,
            framed_input,
            takeover,
            attachment_id,
        )
    })
}

#[allow(clippy::too_many_arguments)]
async fn serve_persistent_pty_ws(
    socket: WebSocket,
    pty: pigu_pty::pty::PtyManager,
    pty_id: String,
    cursor: i64,
    role: String,
    framed_input: bool,
    takeover: bool,
    attachment_id: String,
) {
    let (mut sink, mut stream) = socket.split();
    let Ok(mut attachment) = pty.attach(&pty_id, Some(cursor), &attachment_id, &role, takeover)
    else {
        let _ = sink
            .send(WsMessage::Close(Some(CloseFrame {
                code: 4404,
                reason: "terminal unavailable".into(),
            })))
            .await;
        return;
    };

    let attached_msg = json!({
        "type": "attached",
        "attachmentID": attachment_id,
        "inputProtocol": i32::from(framed_input),
        "info": attachment.info,
        "role": attachment.role,
        "generation": attachment.generation,
        "replay": {
            "requestedOffset": attachment.requested_offset,
            "availableOffset": attachment.available_offset,
            "endOffset": attachment.end_offset,
            "truncated": attachment.truncated,
        }
    })
    .to_string();
    if sink
        .send(WsMessage::Text(attached_msg.into()))
        .await
        .is_err()
    {
        return;
    }

    if !attachment.replay.is_empty()
        && sink
            .send(WsMessage::Binary(attachment.replay.into()))
            .await
            .is_err()
    {
        return;
    }

    let replay_done = json!({
        "type": "replay_complete",
        "endOffset": attachment.end_offset,
    })
    .to_string();
    if sink
        .send(WsMessage::Text(replay_done.into()))
        .await
        .is_err()
    {
        return;
    }

    let pty_for_in = pty.clone();
    let id_for_in = pty_id.clone();
    let att_for_in = attachment_id.clone();
    let default_size = attachment.info.size;

    let outbound = async move {
        loop {
            match attachment.rx.recv().await {
                Ok(PtyStreamEvent::Output { data, .. }) => {
                    if sink.send(WsMessage::Binary(data.into())).await.is_err() {
                        break;
                    }
                }
                Ok(PtyStreamEvent::Resized {
                    cols,
                    rows,
                    checkpoint_b64,
                }) => {
                    let msg = json!({
                        "type": "resized",
                        "cols": cols,
                        "rows": rows,
                        "checkpoint": checkpoint_b64,
                    })
                    .to_string();
                    if sink.send(WsMessage::Text(msg.into())).await.is_err() {
                        break;
                    }
                }
                Ok(PtyStreamEvent::ControllerChanged {
                    attachment_id: next_att,
                }) => {
                    let msg = json!({
                        "type": "controller_changed",
                        "attachmentID": next_att,
                    })
                    .to_string();
                    if sink.send(WsMessage::Text(msg.into())).await.is_err() {
                        break;
                    }
                }
                Ok(PtyStreamEvent::TitleChanged { title }) => {
                    let msg = json!({
                        "type": "title_changed",
                        "title": title,
                    })
                    .to_string();
                    if sink.send(WsMessage::Text(msg.into())).await.is_err() {
                        break;
                    }
                }
                Ok(PtyStreamEvent::Exited { exit_code }) => {
                    let msg = json!({
                        "type": "exited",
                        "exitCode": exit_code,
                    })
                    .to_string();
                    let _ = sink.send(WsMessage::Text(msg.into())).await;
                    let _ = sink
                        .send(WsMessage::Close(Some(CloseFrame {
                            code: 1000,
                            reason: "".into(),
                        })))
                        .await;
                    break;
                }
                Ok(PtyStreamEvent::Closed) => {
                    let _ = sink
                        .send(WsMessage::Close(Some(CloseFrame {
                            code: 1000,
                            reason: "".into(),
                        })))
                        .await;
                    break;
                }
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            }
        }
    };

    let inbound = async move {
        while let Some(Ok(msg)) = stream.next().await {
            let data: Vec<u8> = match msg {
                WsMessage::Binary(b) => b.to_vec(),
                WsMessage::Text(t) => t.as_bytes().to_vec(),
                WsMessage::Close(_) => break,
                _ => continue,
            };
            if !framed_input {
                let _ = pty_for_in.write_input(
                    &id_for_in,
                    Some(&att_for_in),
                    Some(default_size),
                    &data,
                );
                continue;
            }
            if data.len() < 5 {
                continue;
            }
            let frame_type = data[0];
            let cols = u16::from_be_bytes([data[1], data[2]]);
            let rows = u16::from_be_bytes([data[3], data[4]]);
            if (frame_type != 0 && frame_type != 1) || cols == 0 || rows == 0 {
                continue;
            }
            if frame_type == 0 {
                let _ = pty_for_in.control(&id_for_in, &att_for_in, cols, rows);
            } else {
                let _ = pty_for_in.write_input(
                    &id_for_in,
                    Some(&att_for_in),
                    Some(PtySize { cols, rows }),
                    &data[5..],
                );
            }
        }
    };

    tokio::select! {
        () = outbound => {}
        () = inbound => {}
    }
}
