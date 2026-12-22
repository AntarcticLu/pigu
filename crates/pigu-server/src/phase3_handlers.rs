//! Phase 3 Axum handlers: `SubAgent` RPC (4 methods), Team/Swarm RPC (10 methods),
//! and all 14 `/api/experimental/mobile/*` HTTP routes.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use pigu_mobile::MobileManager;
use pigu_schema::api::{ApiErrorBody, RpcCallInput, RpcCallOutput};
use pigu_schema::mobile::{
    CreateRobotPayload, FeishuQrPollPayload, ImportRobotPayload, MobileTranscribePayload,
    RemoteServerSyncPayload, SimulateInboundPayload, UpdateMobileSettingsPayload,
    UpdateRobotPayload, WeixinQrPollPayload,
};
use pigu_schema::swarm::{
    SubagentSetEnabledInput, SubagentSetModelInput, SubagentSetTargetInput, SubagentSnapshotInput,
    SwarmAddMemberInput, SwarmPostInput, SwarmRemoveMemberInput, SwarmSetMemberModelInput,
    SwarmSetMemberTargetInput, SwarmSetMemberWorkspaceInput, SwarmSnapshotInput, SwarmStopAllInput,
    SwarmWorktreeActionInput,
};
use pigu_swarm::{SubagentManager, SwarmManager};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::error::ApiError;
use crate::state::PiguServerState;

type HandlerResult<T> = Result<T, ApiError>;

fn require_swarm(state: &PiguServerState) -> HandlerResult<&SwarmManager> {
    state.swarms().ok_or_else(|| {
        ApiError::unavailable("pigu-swarm", "Swarm runtime not active in stateless mode")
    })
}

fn require_subagent(state: &PiguServerState) -> HandlerResult<&SubagentManager> {
    state.subagents().ok_or_else(|| {
        ApiError::unavailable(
            "pigu-subagent",
            "SubAgent runtime not active in stateless mode",
        )
    })
}

fn require_mobile(state: &PiguServerState) -> HandlerResult<&MobileManager> {
    state.mobile().ok_or_else(|| {
        ApiError::unavailable("pigu-mobile", "Mobile runtime not active in stateless mode")
    })
}

fn parse_rpc_input<T: DeserializeOwned>(val: Value) -> HandlerResult<T> {
    serde_json::from_value(val).map_err(|e| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            ApiErrorBody::RpcError {
                kind: "rpc.invalid_input".into(),
                message: format!("Invalid RPC input: {e}"),
                data: None,
            },
        )
    })
}

fn to_rpc_json<T: Serialize>(value: &T) -> HandlerResult<Value> {
    serde_json::to_value(value).map_err(|e| ApiError::unavailable("pigu-rpc", e.to_string()))
}

// ============================================================================
// Team / Swarm RPC (10 methods)
// POST /api/rpc/pigu.swarm/{method} & /api/rpc/opencode.swarm/{method}
// ============================================================================

/// Handles all 10 Team/Swarm RPC methods natively in Rust.
pub async fn swarm_rpc(
    State(state): State<PiguServerState>,
    Path(method): Path<String>,
    Json(payload): Json<RpcCallInput>,
) -> HandlerResult<Json<RpcCallOutput>> {
    let mgr = require_swarm(&state)?;
    let input_val = payload.input.unwrap_or_else(|| json!({}));

    let output = match method.as_str() {
        "snapshot" => {
            let input: SwarmSnapshotInput = serde_json::from_value(input_val).unwrap_or_default();
            to_rpc_json(&mgr.snapshot(&input).await?)?
        }
        "post" => {
            let input: SwarmPostInput = parse_rpc_input(input_val)?;
            to_rpc_json(&mgr.post(&input).await?)?
        }
        "addMember" => {
            let input: SwarmAddMemberInput = parse_rpc_input(input_val)?;
            to_rpc_json(&mgr.add_member(&input).await?)?
        }
        "removeMember" => {
            let input: SwarmRemoveMemberInput = parse_rpc_input(input_val)?;
            to_rpc_json(&mgr.remove_member(&input).await?)?
        }
        "setMemberModel" => {
            let input: SwarmSetMemberModelInput = parse_rpc_input(input_val)?;
            to_rpc_json(&mgr.set_member_model(&input).await?)?
        }
        "setMemberWorkspace" => {
            let input: SwarmSetMemberWorkspaceInput = parse_rpc_input(input_val)?;
            to_rpc_json(&mgr.set_member_workspace(&input).await?)?
        }
        "setMemberTarget" => {
            let input: SwarmSetMemberTargetInput = parse_rpc_input(input_val)?;
            to_rpc_json(&mgr.set_member_target(&input).await?)?
        }
        "stopAll" => {
            let input: SwarmStopAllInput = parse_rpc_input(input_val)?;
            to_rpc_json(&mgr.stop_all(&input).await?)?
        }
        "mergeWorktree" => {
            let input: SwarmWorktreeActionInput = parse_rpc_input(input_val)?;
            to_rpc_json(&mgr.merge_worktree(&input).await?)?
        }
        "worktreeDiff" => {
            let input: SwarmWorktreeActionInput = parse_rpc_input(input_val)?;
            to_rpc_json(&mgr.worktree_diff(&input).await?)?
        }
        other => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                ApiErrorBody::RpcError {
                    kind: "rpc.method_not_found".into(),
                    message: format!("Unknown swarm RPC method: {other}"),
                    data: None,
                },
            ));
        }
    };

    Ok(Json(RpcCallOutput {
        output: Some(output),
    }))
}

// ============================================================================
// SubAgent RPC (4 methods)
// POST /api/rpc/pigu.subagent/{method} & /api/rpc/opencode.subagent/{method}
// ============================================================================

/// Handles all 4 `SubAgent` RPC methods natively in Rust.
pub async fn subagent_rpc(
    State(state): State<PiguServerState>,
    Path(method): Path<String>,
    Json(payload): Json<RpcCallInput>,
) -> HandlerResult<Json<RpcCallOutput>> {
    let mgr = require_subagent(&state)?;
    let input_val = payload.input.unwrap_or_else(|| json!({}));

    let output = match method.as_str() {
        "snapshot" => {
            let input: SubagentSnapshotInput =
                serde_json::from_value(input_val).unwrap_or_default();
            to_rpc_json(&mgr.snapshot(&input))?
        }
        "setModel" => {
            let input: SubagentSetModelInput = parse_rpc_input(input_val)?;
            to_rpc_json(&mgr.set_model(&input)?)?
        }
        "setEnabled" => {
            let input: SubagentSetEnabledInput = parse_rpc_input(input_val)?;
            to_rpc_json(&mgr.set_enabled(&input)?)?
        }
        "setTarget" => {
            let input: SubagentSetTargetInput = parse_rpc_input(input_val)?;
            to_rpc_json(&mgr.set_target(&input)?)?
        }
        other => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                ApiErrorBody::RpcError {
                    kind: "rpc.method_not_found".into(),
                    message: format!("Unknown subagent RPC method: {other}"),
                    data: None,
                },
            ));
        }
    };

    Ok(Json(RpcCallOutput {
        output: Some(output),
    }))
}

// ============================================================================
// Mobile 5-Platform Remote Bot HTTP API (14 endpoints)
// ============================================================================

/// `GET /api/experimental/mobile/settings`
pub async fn mobile_settings_get(
    State(state): State<PiguServerState>,
) -> HandlerResult<impl IntoResponse> {
    let mgr = require_mobile(&state)?;
    let data = mgr.get_settings().await;
    Ok(Json(json!({ "data": data })))
}

/// `PATCH /api/experimental/mobile/settings`
pub async fn mobile_settings_update(
    State(state): State<PiguServerState>,
    Json(payload): Json<UpdateMobileSettingsPayload>,
) -> HandlerResult<impl IntoResponse> {
    let mgr = require_mobile(&state)?;
    let data = mgr.update_settings(&payload).await?;
    Ok(Json(json!({ "data": data })))
}

/// `GET /api/experimental/mobile/robots`
pub async fn mobile_robots_list(
    State(state): State<PiguServerState>,
) -> HandlerResult<impl IntoResponse> {
    let mgr = require_mobile(&state)?;
    let data = mgr.list_robots().await;
    Ok(Json(json!({ "data": data })))
}

/// `POST /api/experimental/mobile/robots`
pub async fn mobile_robots_create(
    State(state): State<PiguServerState>,
    Json(payload): Json<CreateRobotPayload>,
) -> HandlerResult<impl IntoResponse> {
    let mgr = require_mobile(&state)?;
    let data = mgr.create_robot(payload).await?;
    Ok(Json(json!({ "data": data })))
}

/// `PATCH /api/experimental/mobile/robots/{robot_id}`
pub async fn mobile_robots_update(
    State(state): State<PiguServerState>,
    Path(robot_id): Path<String>,
    Json(payload): Json<UpdateRobotPayload>,
) -> HandlerResult<impl IntoResponse> {
    let mgr = require_mobile(&state)?;
    let data = mgr.update_robot(&robot_id, payload).await?;
    Ok(Json(json!({ "data": data })))
}

/// `DELETE /api/experimental/mobile/robots/{robot_id}`
pub async fn mobile_robots_delete(
    State(state): State<PiguServerState>,
    Path(robot_id): Path<String>,
) -> HandlerResult<StatusCode> {
    let mgr = require_mobile(&state)?;
    mgr.delete_robot(&robot_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/experimental/mobile/import`
pub async fn mobile_robots_import(
    State(state): State<PiguServerState>,
    Json(payload): Json<ImportRobotPayload>,
) -> HandlerResult<impl IntoResponse> {
    let mgr = require_mobile(&state)?;
    let data = mgr.import_robot(&payload).await?;
    Ok(Json(json!({ "data": data })))
}

/// `POST /api/experimental/mobile/qr/feishu/begin`
pub async fn mobile_qr_feishu_begin(
    State(state): State<PiguServerState>,
) -> HandlerResult<impl IntoResponse> {
    let mgr = require_mobile(&state)?;
    let data = mgr.feishu_qr_begin().await?;
    Ok(Json(json!({ "data": data })))
}

/// `POST /api/experimental/mobile/qr/feishu/poll`
pub async fn mobile_qr_feishu_poll(
    State(state): State<PiguServerState>,
    Json(payload): Json<FeishuQrPollPayload>,
) -> HandlerResult<impl IntoResponse> {
    let mgr = require_mobile(&state)?;
    let data = mgr.feishu_qr_poll(&payload).await?;
    Ok(Json(json!({ "data": data })))
}

/// `POST /api/experimental/mobile/qr/weixin/begin`
pub async fn mobile_qr_weixin_begin(
    State(state): State<PiguServerState>,
) -> HandlerResult<impl IntoResponse> {
    let mgr = require_mobile(&state)?;
    let data = mgr.weixin_qr_begin().await?;
    Ok(Json(json!({ "data": data })))
}

/// `POST /api/experimental/mobile/qr/weixin/poll`
pub async fn mobile_qr_weixin_poll(
    State(state): State<PiguServerState>,
    Json(payload): Json<WeixinQrPollPayload>,
) -> HandlerResult<impl IntoResponse> {
    let mgr = require_mobile(&state)?;
    let data = mgr.weixin_qr_poll(&payload).await?;
    Ok(Json(json!({ "data": data })))
}

/// `POST /api/experimental/mobile/remotes`
pub async fn mobile_remotes_sync(
    State(state): State<PiguServerState>,
    Json(payload): Json<RemoteServerSyncPayload>,
) -> HandlerResult<StatusCode> {
    let mgr = require_mobile(&state)?;
    mgr.sync_remotes(payload);
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/experimental/mobile/transcribe`
pub async fn mobile_transcribe(
    State(state): State<PiguServerState>,
    Json(payload): Json<MobileTranscribePayload>,
) -> HandlerResult<impl IntoResponse> {
    let mgr = require_mobile(&state)?;
    let data = mgr.transcribe_audio(&payload).await?;
    Ok(Json(json!({ "data": data })))
}

/// `POST /api/experimental/mobile/simulate`
pub async fn mobile_simulate(
    State(state): State<PiguServerState>,
    Json(payload): Json<SimulateInboundPayload>,
) -> HandlerResult<impl IntoResponse> {
    let mgr = require_mobile(&state)?;
    let data = mgr.simulate_inbound(payload).await?;
    Ok(Json(json!({ "data": data })))
}
