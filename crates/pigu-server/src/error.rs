//! Wire-compatible Axum error responses mapping `HostError` and `DbError` to `ApiErrorBody`.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use pigu_core::CoreError;
use pigu_db::DbError;
use pigu_mobile::MobileError;
use pigu_pty::HostError;
use pigu_schema::api::{ApiErrorBody, LocationRef, WorktreeErrorData};
use pigu_swarm::SwarmError;
use pigu_tools::ToolError;

/// HTTP error wrapper producing exact JSON tagged error envelopes with matching status codes.
#[derive(Debug)]
pub struct ApiError {
    /// HTTP status code.
    pub status: StatusCode,
    /// Structured JSON error body.
    pub body: ApiErrorBody,
}

impl ApiError {
    /// Constructs an `ApiError` directly.
    #[must_use]
    pub fn new(status: StatusCode, body: ApiErrorBody) -> Self {
        Self { status, body }
    }

    /// Convenience 400 `InvalidRequestError`.
    #[must_use]
    pub fn invalid_request(message: impl Into<String>, field: Option<&str>) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            ApiErrorBody::InvalidRequestError {
                message: message.into(),
                kind: None,
                field: field.map(str::to_owned),
            },
        )
    }

    /// Convenience 403 `ForbiddenError`.
    #[must_use]
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            ApiErrorBody::ForbiddenError {
                message: message.into(),
            },
        )
    }

    /// Convenience 404 resource-not-found error.
    #[must_use]
    pub fn not_found(message: impl Into<String>) -> Self {
        let msg = message.into();
        Self::new(
            StatusCode::NOT_FOUND,
            ApiErrorBody::FileNotFoundError {
                path: msg.clone(),
                message: msg,
            },
        )
    }

    /// Convenience 404 `ProjectNotFoundError`.
    #[must_use]
    pub fn project_not_found(project_id: impl Into<String>) -> Self {
        let id = project_id.into();
        Self::new(
            StatusCode::NOT_FOUND,
            ApiErrorBody::ProjectNotFoundError {
                message: format!("Project not found: {id}"),
                project_id: id,
            },
        )
    }

    /// Convenience 503 `ServiceUnavailableError`.
    #[must_use]
    pub fn unavailable(service: &str, message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ApiErrorBody::ServiceUnavailableError {
                message: message.into(),
                service: Some(service.to_owned()),
            },
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(self.body)).into_response()
    }
}

impl From<HostError> for ApiError {
    fn from(err: HostError) -> Self {
        match err {
            HostError::NotFound { path } => Self::new(
                StatusCode::NOT_FOUND,
                ApiErrorBody::FileNotFoundError {
                    message: format!("File not found: {path}"),
                    path,
                },
            ),
            HostError::LocationNotFound { directory } => Self::new(
                StatusCode::NOT_FOUND,
                ApiErrorBody::LocationNotFoundError {
                    message: format!("Location not found: {directory}"),
                    location: LocationRef { directory },
                },
            ),
            HostError::InvalidInput {
                message,
                kind,
                field,
            } => Self::new(
                StatusCode::BAD_REQUEST,
                ApiErrorBody::InvalidRequestError {
                    message,
                    kind,
                    field,
                },
            ),
            HostError::Conflict { message, resource } => Self::new(
                StatusCode::CONFLICT,
                ApiErrorBody::ConflictError { message, resource },
            ),
            HostError::Vcs(message) => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                ApiErrorBody::ServiceUnavailableError {
                    message,
                    service: Some("vcs".into()),
                },
            ),
            HostError::Worktree {
                message,
                force_required,
            } => Self::new(
                StatusCode::BAD_REQUEST,
                ApiErrorBody::WorktreeError {
                    name: "WorktreeError".into(),
                    data: WorktreeErrorData {
                        message,
                        force_required: force_required.then_some(true),
                    },
                },
            ),
            HostError::PtyNotFound { pty_id } | HostError::PtyExited { pty_id } => Self::new(
                StatusCode::NOT_FOUND,
                ApiErrorBody::PtyNotFoundError {
                    message: format!("PTY session not found: {pty_id}"),
                    pty_id,
                },
            ),
            HostError::Unavailable { service, message } => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                ApiErrorBody::ServiceUnavailableError {
                    message,
                    service: Some(service),
                },
            ),
            HostError::Io(io_err) => Self::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                ApiErrorBody::ServiceUnavailableError {
                    message: io_err.to_string(),
                    service: Some("pigu-host".into()),
                },
            ),
        }
    }
}

impl From<DbError> for ApiError {
    fn from(err: DbError) -> Self {
        match err {
            DbError::ProjectNotFound(project_id) => Self::project_not_found(project_id),
            DbError::SessionNotFound(session_id) => Self::new(
                StatusCode::NOT_FOUND,
                ApiErrorBody::SessionNotFoundError {
                    message: format!("Session not found: {session_id}"),
                    session_id,
                },
            ),
            DbError::MessageNotFound(message_id) => Self::new(
                StatusCode::NOT_FOUND,
                ApiErrorBody::MessageNotFoundError {
                    message: format!("Message not found: {message_id}"),
                    message_id,
                },
            ),
            DbError::InboxConflict { id, reason } => Self::new(
                StatusCode::CONFLICT,
                ApiErrorBody::ConflictError {
                    message: reason,
                    resource: Some(id),
                },
            ),
            DbError::PermissionNotFound(id) => Self::new(
                StatusCode::NOT_FOUND,
                ApiErrorBody::PermissionSavedNotFoundError {
                    message: format!("Saved permission not found: {id}"),
                    id,
                },
            ),
            DbError::PermissionConflict { action, resource } => Self::new(
                StatusCode::CONFLICT,
                ApiErrorBody::ConflictError {
                    message: format!("A saved permission already allows {action} for {resource}"),
                    resource: Some(resource),
                },
            ),
            other => Self::unavailable("pigu-db", other.to_string()),
        }
    }
}

impl From<CoreError> for ApiError {
    fn from(err: CoreError) -> Self {
        match err {
            CoreError::Db(db) => Self::from(db),
            CoreError::SessionNotFound(session_id) => Self::new(
                StatusCode::NOT_FOUND,
                ApiErrorBody::SessionNotFoundError {
                    message: format!("Session not found: {session_id}"),
                    session_id,
                },
            ),
            CoreError::SessionBusy(session_id) => Self::new(
                StatusCode::CONFLICT,
                ApiErrorBody::SessionBusyError {
                    message: format!("Session is busy: {session_id}"),
                    session_id,
                },
            ),
            CoreError::MessageNotFound(message_id) => Self::new(
                StatusCode::NOT_FOUND,
                ApiErrorBody::MessageNotFoundError {
                    message: format!("Message not found: {message_id}"),
                    message_id,
                },
            ),
            CoreError::AgentNotFound(agent_id) => Self::new(
                StatusCode::NOT_FOUND,
                ApiErrorBody::AgentNotFoundError {
                    message: format!("Agent not found: {agent_id}"),
                    agent_id,
                },
            ),
            CoreError::PermissionNotFound(request_id) => Self::new(
                StatusCode::NOT_FOUND,
                ApiErrorBody::PermissionNotFoundError {
                    message: format!("Permission request not found: {request_id}"),
                    request_id,
                },
            ),
            CoreError::PermissionSavedNotFound(id) => Self::new(
                StatusCode::NOT_FOUND,
                ApiErrorBody::PermissionSavedNotFoundError {
                    message: format!("Saved permission not found: {id}"),
                    id,
                },
            ),
            CoreError::FormNotFound(id) => Self::new(
                StatusCode::NOT_FOUND,
                ApiErrorBody::FormNotFoundError {
                    message: format!("Form not found: {id}"),
                    id,
                },
            ),
            CoreError::FormAlreadySettled(id) => Self::new(
                StatusCode::CONFLICT,
                ApiErrorBody::FormAlreadySettledError {
                    message: format!("Form is already settled: {id}"),
                    id,
                },
            ),
            CoreError::SdkToolNotFound(name) => Self::new(
                StatusCode::NOT_FOUND,
                ApiErrorBody::RpcError {
                    kind: "sdk.tool_not_found".into(),
                    message: format!("SDK tool not found: {name}"),
                    data: None,
                },
            ),
            CoreError::SdkToolCallNotFound(call_id) => Self::new(
                StatusCode::NOT_FOUND,
                ApiErrorBody::RpcError {
                    kind: "sdk.tool_call_not_found".into(),
                    message: format!("SDK tool call not found: {call_id}"),
                    data: None,
                },
            ),
            CoreError::Conflict { resource, message } => Self::new(
                StatusCode::CONFLICT,
                ApiErrorBody::ConflictError {
                    message,
                    resource: Some(resource),
                },
            ),
            CoreError::InvalidRequest(message) => Self::invalid_request(message, None),
            CoreError::NoModelConfigured(message) => Self::unavailable("pigu-providers", message),
            CoreError::Provider(p) => Self::unavailable("pigu-providers", p.to_string()),
            CoreError::Tool(t) => Self::from(t),
        }
    }
}

impl From<ToolError> for ApiError {
    fn from(err: ToolError) -> Self {
        match err {
            ToolError::McpNotFound(server) => Self::new(
                StatusCode::NOT_FOUND,
                ApiErrorBody::McpServerNotFoundError {
                    message: format!("MCP server not found: {server}"),
                    server,
                },
            ),
            ToolError::InvalidInput(msg) => Self::invalid_request(msg, None),
            ToolError::PermissionDenied(msg) => Self::forbidden(msg),
            other => Self::unavailable("pigu-tools", other.to_string()),
        }
    }
}

impl From<SwarmError> for ApiError {
    fn from(err: SwarmError) -> Self {
        match err {
            SwarmError::InvalidInput(msg) => Self::invalid_request(msg, None),
            SwarmError::NotFound(msg) => Self::new(
                StatusCode::NOT_FOUND,
                ApiErrorBody::RpcError {
                    kind: "swarm.not_found".into(),
                    message: msg,
                    data: None,
                },
            ),
            SwarmError::Core(c) => Self::from(c),
            other => Self::unavailable("pigu-swarm", other.to_string()),
        }
    }
}

impl From<MobileError> for ApiError {
    fn from(err: MobileError) -> Self {
        match err {
            MobileError::InvalidInput(msg) => Self::new(
                StatusCode::BAD_REQUEST,
                ApiErrorBody::InvalidRequestError {
                    message: msg,
                    kind: Some("mobile".into()),
                    field: None,
                },
            ),
            MobileError::NotFound(msg) => Self::new(
                StatusCode::NOT_FOUND,
                ApiErrorBody::InvalidRequestError {
                    message: msg,
                    kind: Some("mobile".into()),
                    field: None,
                },
            ),
            MobileError::Core(c) => Self::from(c),
            MobileError::Db(d) => Self::from(d),
            other => Self::new(
                StatusCode::BAD_REQUEST,
                ApiErrorBody::InvalidRequestError {
                    message: other.to_string(),
                    kind: Some("mobile".into()),
                    field: None,
                },
            ),
        }
    }
}
