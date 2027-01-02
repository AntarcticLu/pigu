//! Composable Axum routers for Phase 1 Strangler-Fig embedding and standalone `pigu serve`.

use axum::Router;
use axum::middleware;
use axum::routing::{delete, get, patch, post, put};
use tokio::net::TcpListener;
use tracing::info;

use crate::auth::{basic_auth_middleware, cors_middleware};
use crate::handlers;
use crate::phase2_handlers;
use crate::phase3_handlers;
use crate::phase4_handlers;
use crate::sdk_handlers;
use crate::state::PiguServerState;

/// Builds the embeddable Phase 1 Strangler-Fig router containing all stateless host IO,
/// Git/VCS inspection, Skill discovery, Visual Memory RPC, and native `portable-pty` routes.
///
/// Safe to merge ahead of the Tauri loopback reverse proxy fallback with zero DB/SSE split-brain.
pub fn build_strangler_router(state: PiguServerState) -> Router {
    Router::new()
        .route("/api/pigu/health", get(handlers::health))
        // Filesystem
        .route("/api/fs/list", get(handlers::fs_list))
        .route("/api/fs/find", get(handlers::fs_find))
        .route("/api/fs/read/{*path}", get(handlers::fs_read))
        .route("/api/experimental/fs/write", post(handlers::fs_write))
        .route("/api/experimental/fs/mkdir", post(handlers::fs_mkdir))
        .route("/api/experimental/fs/remove", delete(handlers::fs_remove))
        .route("/api/experimental/fs/rename", post(handlers::fs_rename))
        .route(
            "/api/experimental/fs/watch",
            post(handlers::fs_watch_noop).delete(handlers::fs_watch_noop),
        )
        // Jupyter / Python Notebook kernels
        .route(
            "/api/experimental/notebook/kernels",
            get(handlers::notebook_kernels),
        )
        .route(
            "/api/experimental/notebook/execute",
            post(handlers::notebook_execute),
        )
        .route(
            "/api/experimental/notebook/interrupt",
            post(handlers::notebook_interrupt),
        )
        .route(
            "/api/experimental/notebook/restart",
            post(handlers::notebook_restart),
        )
        .route(
            "/api/experimental/notebook/kernel",
            delete(handlers::notebook_shutdown),
        )
        // Git / VCS read routes
        .route("/api/vcs", get(handlers::vcs_get))
        .route("/api/vcs/base", get(handlers::vcs_base_handler))
        .route("/api/vcs/status", get(handlers::vcs_status_handler))
        .route("/api/vcs/branch", get(handlers::vcs_branches_handler))
        .route("/api/vcs/diff", get(handlers::vcs_diff_handler))
        // Skill discovery
        .route("/api/skill", get(handlers::skill_list))
        // Visual Memory RPC (both pure pigu and transitional frontend RPC ID)
        .route("/api/rpc/pigu.memory/{method}", post(handlers::memory_rpc))
        .route(
            "/api/rpc/opencode.memory/{method}",
            post(handlers::memory_rpc),
        )
        // Location-scoped PTY
        .route(
            "/api/pty",
            get(handlers::pty_list).post(handlers::pty_create),
        )
        .route(
            "/api/pty/{pty_id}",
            get(handlers::pty_get)
                .put(handlers::pty_update)
                .delete(handlers::pty_remove),
        )
        .route(
            "/api/pty/{pty_id}/connect-token",
            post(handlers::pty_connect_token),
        )
        .route("/api/pty/{pty_id}/connect", get(handlers::pty_connect))
        // Persistent Session-scoped PTY
        .route(
            "/api/experimental/session/{session_id}/terminal",
            get(handlers::persistent_pty_list).post(handlers::persistent_pty_create),
        )
        .route(
            "/api/experimental/session/{session_id}/terminal/read",
            get(handlers::persistent_pty_read),
        )
        .route(
            "/api/experimental/persistent-pty/shutdown",
            post(handlers::persistent_pty_shutdown),
        )
        .route(
            "/api/experimental/persistent-pty/handoff",
            post(handlers::persistent_pty_handoff),
        )
        .route(
            "/api/experimental/persistent-pty/{pty_id}",
            get(handlers::persistent_pty_get)
                .put(handlers::persistent_pty_update)
                .delete(handlers::persistent_pty_remove),
        )
        .route(
            "/api/experimental/persistent-pty/{pty_id}/snapshot",
            get(handlers::persistent_pty_snapshot),
        )
        .route(
            "/api/experimental/persistent-pty/{pty_id}/connect-token",
            post(handlers::persistent_pty_connect_token),
        )
        .route(
            "/api/experimental/persistent-pty/{pty_id}/connect",
            get(handlers::persistent_pty_connect),
        )
        .with_state(state)
}

/// Builds the full standalone Pigu Rust server router (Phase 1 routes + DB-backed Project,
/// Worktree, VCS init, External Session Sync, Health/Info, and Basic Auth).
pub fn build_standalone_router(state: PiguServerState) -> Router {
    let db_routes = Router::new()
        .route("/global/health", get(handlers::health))
        .route("/api/info", get(handlers::server_info))
        .route("/api/openapi.json", get(sdk_handlers::openapi_spec))
        .route("/api/location", get(handlers::location_get))
        .route(
            "/api/location/reload",
            post(phase2_handlers::location_reload),
        )
        .route("/api/vcs/init", post(handlers::vcs_init_handler))
        .route("/api/project", get(handlers::project_list))
        .route("/api/project/{project_id}", patch(handlers::project_update))
        .route(
            "/api/experimental/project/{project_id}",
            delete(handlers::project_remove),
        )
        .route(
            "/api/worktree",
            get(handlers::worktree_list_handler)
                .post(handlers::worktree_create_handler)
                .delete(handlers::worktree_remove_handler),
        )
        .route(
            "/api/worktree/refresh",
            post(handlers::worktree_refresh_handler),
        )
        .route(
            "/api/pigu/external/sync",
            post(handlers::external_sync_handler),
        )
        // Phase 2: Real-time SSE Event Bus
        .route("/api/event", get(phase2_handlers::event_subscribe))
        // Phase 2: Providers, Models, Agents
        .route("/api/provider", get(phase2_handlers::provider_list))
        .route(
            "/api/provider/{provider_id}",
            get(phase2_handlers::provider_get),
        )
        .route("/api/model", get(phase2_handlers::model_list))
        .route("/api/model/default", get(phase2_handlers::model_default))
        .route(
            "/api/agent",
            get(phase2_handlers::agent_list).post(sdk_handlers::agent_register),
        )
        .route(
            "/api/agent/{agent_id}",
            get(phase2_handlers::agent_get).delete(sdk_handlers::agent_remove),
        )
        // Cross-language SDK callback tools
        .route(
            "/api/sdk/tool",
            get(sdk_handlers::sdk_tool_list)
                .post(sdk_handlers::sdk_tool_register)
                .delete(sdk_handlers::sdk_tool_unregister_owner),
        )
        .route(
            "/api/sdk/tool/{name}",
            delete(sdk_handlers::sdk_tool_unregister),
        )
        .route("/api/sdk/tool/call", get(sdk_handlers::sdk_tool_call_list))
        .route(
            "/api/sdk/tool/call/{call_id}/reply",
            post(sdk_handlers::sdk_tool_call_reply),
        )
        .route(
            "/api/sdk/provider",
            post(sdk_handlers::sdk_provider_configure),
        )
        .route(
            "/api/sdk/provider/{provider_id}",
            delete(sdk_handlers::sdk_provider_remove),
        )
        // Phase 2: Sessions, Inbox, Messages, Execution Control
        .route(
            "/api/session",
            get(phase2_handlers::session_list).post(phase2_handlers::session_create),
        )
        .route("/api/session/active", get(phase2_handlers::session_active))
        .route(
            "/api/session/{session_id}",
            get(phase2_handlers::session_get)
                .patch(phase2_handlers::session_update)
                .delete(phase2_handlers::session_remove),
        )
        .route(
            "/api/session/{session_id}/view",
            post(phase2_handlers::session_view),
        )
        .route(
            "/api/session/{session_id}/agent",
            post(phase2_handlers::session_switch_agent),
        )
        .route(
            "/api/session/{session_id}/model",
            post(phase2_handlers::session_switch_model),
        )
        .route(
            "/api/session/{session_id}/prompt",
            post(phase2_handlers::session_prompt),
        )
        .route(
            "/api/session/{session_id}/synthetic",
            post(phase2_handlers::session_synthetic),
        )
        .route(
            "/api/session/{session_id}/compact",
            post(phase2_handlers::session_compact),
        )
        .route(
            "/api/session/{session_id}/interrupt",
            post(phase2_handlers::session_interrupt),
        )
        .route(
            "/api/session/{session_id}/wait",
            post(phase2_handlers::session_wait),
        )
        .route(
            "/api/experimental/session/{session_id}/wait",
            post(phase2_handlers::session_wait),
        )
        .route(
            "/api/session/{session_id}/background",
            post(phase2_handlers::session_background),
        )
        .route(
            "/api/session/{session_id}/generate",
            post(phase2_handlers::session_generate),
        )
        .route(
            "/api/experimental/session/import",
            post(phase2_handlers::session_import),
        )
        .route(
            "/api/session/{session_id}/fork",
            post(phase2_handlers::session_fork),
        )
        .route(
            "/api/session/{session_id}/revert/stage",
            post(phase2_handlers::session_revert_stage),
        )
        .route(
            "/api/session/{session_id}/revert",
            delete(phase2_handlers::session_revert_clear),
        )
        .route(
            "/api/session/{session_id}/revert/commit",
            post(phase2_handlers::session_revert_commit),
        )
        .route(
            "/api/session/{session_id}/diff",
            get(phase4_handlers::session_diff),
        )
        .route(
            "/api/session/{session_id}/command",
            post(phase4_handlers::session_command),
        )
        .route(
            "/api/experimental/session/{session_id}/skill",
            post(phase4_handlers::session_skill),
        )
        .route(
            "/api/session/{session_id}/move",
            post(phase4_handlers::session_move),
        )
        .route(
            "/api/session/{session_id}/shell",
            post(phase2_handlers::session_shell),
        )
        .route(
            "/api/session/{session_id}/context",
            get(phase2_handlers::session_context),
        )
        .route(
            "/api/session/{session_id}/inbox",
            get(phase2_handlers::session_inbox_list),
        )
        .route(
            "/api/session/{session_id}/inbox/{inbox_id}",
            delete(phase2_handlers::session_inbox_cancel)
                .patch(phase2_handlers::session_inbox_update),
        )
        .route(
            "/api/session/{session_id}/message",
            get(phase2_handlers::session_message_list),
        )
        .route(
            "/api/session/{session_id}/message/{message_id}",
            get(phase2_handlers::session_message_get),
        )
        // Phase 2: Permissions & Interactive Forms
        .route(
            "/api/permission/request",
            get(phase2_handlers::permission_request_list),
        )
        .route(
            "/api/permission/saved",
            get(phase2_handlers::permission_saved_list),
        )
        .route(
            "/api/permission/saved/{id}",
            patch(phase2_handlers::permission_saved_update)
                .delete(phase2_handlers::permission_saved_remove),
        )
        .route(
            "/api/session/{session_id}/permission",
            get(phase2_handlers::session_permission_list)
                .post(phase2_handlers::session_permission_create),
        )
        .route(
            "/api/session/{session_id}/permission/{request_id}",
            get(phase2_handlers::session_permission_get),
        )
        .route(
            "/api/session/{session_id}/permission/{request_id}/reply",
            post(phase2_handlers::session_permission_reply),
        )
        .route("/api/form", get(phase2_handlers::form_list))
        .route(
            "/api/session/{session_id}/form",
            get(phase2_handlers::session_form_list).post(phase2_handlers::session_form_create),
        )
        .route(
            "/api/session/{session_id}/form/{form_id}",
            get(phase2_handlers::session_form_get).delete(phase2_handlers::session_form_cancel),
        )
        .route(
            "/api/session/{session_id}/form/{form_id}/reply",
            post(phase2_handlers::session_form_reply),
        )
        .route(
            "/api/session/{session_id}/form/{form_id}/cancel",
            post(phase2_handlers::session_form_cancel),
        )
        // Phase 2: Native MCP Client & Voice Transcription
        .route("/api/mcp", get(phase2_handlers::mcp_list))
        .route(
            "/api/mcp/resource",
            get(phase2_handlers::mcp_resource_catalog),
        )
        .route(
            "/api/mcp/{server}",
            put(phase2_handlers::mcp_add).delete(phase2_handlers::mcp_remove),
        )
        .route(
            "/api/mcp/{server}/connect",
            post(phase2_handlers::mcp_connect),
        )
        .route(
            "/api/mcp/{server}/disconnect",
            post(phase2_handlers::mcp_disconnect),
        )
        .route(
            "/api/experimental/mcp/{server}",
            put(phase2_handlers::mcp_add).delete(phase2_handlers::mcp_remove),
        )
        .route(
            "/api/experimental/mcp/{server}/connect",
            post(phase2_handlers::mcp_connect),
        )
        .route(
            "/api/experimental/mcp/{server}/disconnect",
            post(phase2_handlers::mcp_disconnect),
        )
        .route(
            "/api/experimental/voice/models",
            get(phase2_handlers::voice_models),
        )
        .route(
            "/api/experimental/voice/session",
            post(phase2_handlers::voice_session),
        )
        .route(
            "/api/experimental/voice/transcribe",
            post(phase2_handlers::voice_transcribe),
        )
        // Phase 3: Multi-Agent Team/Swarm & SubAgent RPC (pure pigu + transitional opencode IDs)
        .route(
            "/api/rpc/pigu.swarm/{method}",
            post(phase3_handlers::swarm_rpc),
        )
        .route(
            "/api/rpc/opencode.swarm/{method}",
            post(phase3_handlers::swarm_rpc),
        )
        .route(
            "/api/rpc/pigu.subagent/{method}",
            post(phase3_handlers::subagent_rpc),
        )
        .route(
            "/api/rpc/opencode.subagent/{method}",
            post(phase3_handlers::subagent_rpc),
        )
        // Phase 3: Mobile 5-Platform Remote Bots
        .route(
            "/api/experimental/mobile/settings",
            get(phase3_handlers::mobile_settings_get)
                .patch(phase3_handlers::mobile_settings_update),
        )
        .route(
            "/api/experimental/mobile/robots",
            get(phase3_handlers::mobile_robots_list).post(phase3_handlers::mobile_robots_create),
        )
        .route(
            "/api/experimental/mobile/robots/{robot_id}",
            patch(phase3_handlers::mobile_robots_update)
                .delete(phase3_handlers::mobile_robots_delete),
        )
        .route(
            "/api/experimental/mobile/import",
            post(phase3_handlers::mobile_robots_import),
        )
        .route(
            "/api/experimental/mobile/qr/feishu/begin",
            post(phase3_handlers::mobile_qr_feishu_begin),
        )
        .route(
            "/api/experimental/mobile/qr/feishu/poll",
            post(phase3_handlers::mobile_qr_feishu_poll),
        )
        .route(
            "/api/experimental/mobile/qr/weixin/begin",
            post(phase3_handlers::mobile_qr_weixin_begin),
        )
        .route(
            "/api/experimental/mobile/qr/weixin/poll",
            post(phase3_handlers::mobile_qr_weixin_poll),
        )
        .route(
            "/api/experimental/mobile/remotes",
            post(phase3_handlers::mobile_remotes_sync),
        )
        .route(
            "/api/experimental/mobile/transcribe",
            post(phase3_handlers::mobile_transcribe),
        )
        .route(
            "/api/experimental/mobile/simulate",
            post(phase3_handlers::mobile_simulate),
        )
        // Phase 4: SolidJS desktop compatibility routes (Config, Shells, Commands, Plugins, Integrations, Credentials, Usage, Media, Pair)
        .route("/api/config", get(phase4_handlers::config_get))
        .route("/api/config/shell", get(phase4_handlers::config_shells))
        .route(
            "/api/experimental/config",
            patch(phase4_handlers::config_update),
        )
        .route("/api/command", get(phase4_handlers::command_list))
        .route("/api/plugin", get(phase4_handlers::plugin_list))
        .route("/api/plugin/check", post(phase4_handlers::plugin_check))
        .route(
            "/api/actor",
            get(phase4_handlers::actor_get).put(phase4_handlers::actor_update),
        )
        .route("/api/integration", get(phase4_handlers::integration_list))
        .route(
            "/api/integration/{integration_id}",
            get(phase4_handlers::integration_get),
        )
        .route(
            "/api/integration/{integration_id}/connect/key",
            post(phase4_handlers::integration_connect_key),
        )
        .route(
            "/api/credential",
            get(phase4_handlers::credential_list).post(phase4_handlers::credential_create),
        )
        .route(
            "/api/credential/{credential_id}",
            patch(phase4_handlers::credential_update).delete(phase4_handlers::credential_remove),
        )
        .route(
            "/api/credential/{credential_id}/activate",
            post(phase4_handlers::credential_activate),
        )
        .route(
            "/api/experimental/usage/limits",
            get(phase4_handlers::usage_limits),
        )
        .route("/api/reference", get(phase4_handlers::reference_list))
        .route(
            "/api/shell",
            get(phase4_handlers::shell_list).post(phase4_handlers::shell_create),
        )
        .route(
            "/api/shell/{shell_id}",
            get(phase4_handlers::shell_get).delete(phase4_handlers::shell_remove),
        )
        .route(
            "/api/shell/{shell_id}/output",
            get(phase4_handlers::shell_output),
        )
        .route(
            "/api/websearch/provider",
            get(phase4_handlers::websearch_providers),
        )
        .route("/api/websearch", post(phase4_handlers::websearch_query))
        .route(
            "/api/experimental/media/{hash}",
            get(phase4_handlers::media_get),
        )
        .route("/api/pair", post(phase4_handlers::server_pair))
        .route(
            "/api/experimental/migration/v1",
            get(phase4_handlers::migration_v1_status),
        )
        .route(
            "/api/rpc/pigu.goal/{method}",
            post(phase4_handlers::goal_rpc),
        )
        .route(
            "/api/rpc/opencode.goal/{method}",
            post(phase4_handlers::goal_rpc),
        )
        .route(
            "/api/rpc/pigu.sandbox/{method}",
            post(phase4_handlers::sandbox_rpc),
        )
        .route(
            "/api/rpc/opencode.sandbox/{method}",
            post(phase4_handlers::sandbox_rpc),
        )
        .with_state(state.clone());

    build_strangler_router(state.clone())
        .merge(db_routes)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            basic_auth_middleware,
        ))
        .layer(middleware::from_fn_with_state(state, cors_middleware))
}

/// Binds a TCP listener and runs the standalone Pigu Rust HTTP/WebSocket server until shutdown.
pub async fn serve(
    listener: TcpListener,
    state: PiguServerState,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let addr = listener.local_addr()?;
    info!(address = %addr, version = env!("CARGO_PKG_VERSION"), "pigu-server listening");
    let state_for_cleanup = state.clone();
    if let Some(engine) = state.engine() {
        let recovered = engine.recover_claimed_sessions().await;
        if !recovered.is_empty() {
            info!(
                count = recovered.len(),
                "recovered unfinished top-level sessions"
            );
        }
    }
    if let Some(mobile) = state.mobile() {
        mobile.enable_live_connectors().await;
    }
    state.spawn_startup_external_sync();
    let app = build_standalone_router(state);
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown.await;
            state_for_cleanup.shutdown_async().await;
        })
        .await
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use pigu_db::{OpenOptions, PiguDb, ProjectUpsert};
    use tempfile::TempDir;
    use tower::ServiceExt;

    use super::*;
    use crate::state::PiguServerConfig;

    #[tokio::test]
    async fn standalone_router_serves_health_fs_skill_memory_and_project() {
        let dir = TempDir::new().unwrap();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(workspace.join(".agents/skills/demo")).unwrap();
        std::fs::write(workspace.join("hello.txt"), "hello rust world").unwrap();
        std::fs::write(
            workspace.join(".agents/skills/demo/SKILL.md"),
            "---\nname: Demo Skill\ndescription: Runs demo\n---\n# Instructions\n",
        )
        .unwrap();

        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();
        db.upsert_project(&ProjectUpsert {
            id: "proj_1".into(),
            canonical: workspace.display().to_string(),
            vcs: None,
            name: Some("Demo".into()),
        })
        .unwrap();

        let cfg = PiguServerConfig {
            default_directory: workspace.clone(),
            home_dir: dir.path().join("home"),
            config_dir: dir.path().join("config"),
            memory_data_dir: dir.path().join("data"),
            advertised_urls: vec!["http://127.0.0.1:4096".into()],
            password: None,
            cors_origins: Vec::new(),
        };
        let app = build_standalone_router(PiguServerState::with_db(cfg, db));

        // 1. Health check
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/global/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 2. fs.list
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/fs/list")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(
            json["data"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["path"] == "hello.txt")
        );

        // 3. fs.read with Range
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/fs/read/hello.txt")
                    .header("range", "bytes=0-4")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
        let slice = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
        assert_eq!(&slice[..], b"hello");

        // 4. skill.list
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/skill")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(
            json["data"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["id"] == "demo")
        );

        // 5. Memory RPC upsert + snapshot
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/rpc/pigu.memory/upsert")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "input": {
                                "scope": "global",
                                "title": "Prefer Rust",
                                "content": "Zero unwrap in production"
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 6. Project list
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/project")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let projects: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(projects.as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn standalone_router_enforces_basic_auth_and_runs_persistent_pty_rest() {
        use base64::Engine;

        let dir = TempDir::new().unwrap();
        let workspace = dir.path().join("repo");
        std::fs::create_dir_all(&workspace).unwrap();
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();
        let cfg = PiguServerConfig {
            default_directory: workspace.clone(),
            home_dir: dir.path().join("home"),
            config_dir: dir.path().join("config"),
            memory_data_dir: dir.path().join("data"),
            advertised_urls: vec!["http://127.0.0.1:4096".into()],
            password: Some("topsecret".into()),
            cors_origins: Vec::new(),
        };
        let state = PiguServerState::with_db(cfg, db);
        let app = build_standalone_router(state.clone());

        let health = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/global/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(health.status(), StatusCode::OK);

        let unauth = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/info")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        let auth_val = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode("pigu:topsecret")
        );

        let info = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/info")
                    .header("authorization", &auth_val)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(info.status(), StatusCode::OK);

        let created = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/experimental/session/ses_demo/terminal")
                    .header("authorization", &auth_val)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "cwd": workspace.display().to_string(),
                            "title": "Shell 1",
                            "args": [],
                            "env": {}
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::OK);
        let created_json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(created.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        let pty_id = created_json["data"]["id"].as_str().unwrap().to_owned();

        let denied = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!(
                        "/api/experimental/persistent-pty/{pty_id}/connect-token"
                    ))
                    .header("authorization", &auth_val)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);

        let token = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!(
                        "/api/experimental/persistent-pty/{pty_id}/connect-token"
                    ))
                    .header("authorization", &auth_val)
                    .header("x-opencode-ticket", "1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(token.status(), StatusCode::OK);

        let deleted = app
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri(format!("/api/experimental/persistent-pty/{pty_id}"))
                    .header("authorization", &auth_val)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
        state.shutdown();
    }

    #[tokio::test]
    async fn standalone_router_serves_phase2_providers_agents_mcp_and_session_loop() {
        use std::collections::BTreeMap;
        use std::sync::Arc;

        use pigu_providers::{
            ChatRequest, LlmProvider, ProviderRegistry, ProviderResult, StreamChunk,
        };
        use pigu_schema::provider::{
            ModelCapabilities, ModelCost, ModelInfo, ModelLimit, ProviderInfo, ProviderProtocol,
        };
        use pigu_tools::McpManager;
        use tokio::sync::mpsc;
        use tokio_util::sync::CancellationToken;

        struct EchoProvider;

        #[async_trait::async_trait]
        impl LlmProvider for EchoProvider {
            async fn stream(
                &self,
                _request: ChatRequest,
                tx: mpsc::Sender<ProviderResult<StreamChunk>>,
                _cancel: CancellationToken,
            ) -> ProviderResult<()> {
                let _ = tx
                    .send(Ok(StreamChunk::TextDelta("Hello from pure Rust!".into())))
                    .await;
                let _ = tx
                    .send(Ok(StreamChunk::Finish {
                        reason: "stop".into(),
                    }))
                    .await;
                Ok(())
            }
        }

        let dir = TempDir::new().unwrap();
        let workspace = dir.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();

        let providers = ProviderRegistry::empty();
        let mut models = BTreeMap::new();
        models.insert(
            "echo-1".into(),
            ModelInfo {
                id: "echo-1".into(),
                provider_id: "echo".into(),
                name: "Echo".into(),
                protocol: Some(ProviderProtocol::OpenAiChat),
                model_type: "chat".into(),
                limit: ModelLimit::default(),
                cost: ModelCost::default(),
                capabilities: ModelCapabilities::default(),
                variants: Vec::new(),
                status: "active".into(),
                base_url: None,
                modality: None,
            },
        );
        providers.register_override(
            ProviderInfo {
                id: "echo".into(),
                name: "Echo Provider".into(),
                source: "custom".into(),
                env: Vec::new(),
                base_url: None,
                available: true,
                binary_path: None,
                models,
            },
            Arc::new(EchoProvider),
        );

        let cfg = PiguServerConfig {
            default_directory: workspace,
            home_dir: dir.path().join("home"),
            config_dir: dir.path().join("config"),
            memory_data_dir: dir.path().join("data"),
            advertised_urls: vec!["http://127.0.0.1:4096".into()],
            password: None,
            cors_origins: Vec::new(),
        };
        let state = PiguServerState::with_engine_parts(cfg, db, providers, McpManager::new(), true);
        let app = build_standalone_router(state.clone());

        // 1. Agents & Providers list
        let agents_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/agent")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(agents_resp.status(), StatusCode::OK);

        let prov_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/provider/echo")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(prov_resp.status(), StatusCode::OK);

        // 2. Create session -> prompt -> wait -> inspect messages
        let create_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/session")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({ "title": "Phase 2 Test" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_resp.status(), StatusCode::OK);
        let created_json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(create_resp.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        let sid = created_json["data"]["id"].as_str().unwrap().to_owned();

        let prompt_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/session/{sid}/prompt"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({ "text": "Say hello" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(prompt_resp.status(), StatusCode::OK);
        let prompt_json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(prompt_resp.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(prompt_json["data"]["type"], "user");
        assert_eq!(prompt_json["data"]["sessionID"], sid);

        let wait_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/session/{sid}/wait"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(wait_resp.status(), StatusCode::NO_CONTENT);

        // Verify `POST /api/session/{sid}/compact` returns `SessionInbox.Compaction` and completes.
        let compact_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/session/{sid}/compact"))
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::json!({}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(compact_resp.status(), StatusCode::OK);
        let compact_json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(compact_resp.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(compact_json["data"]["type"], "compaction");
        assert_eq!(compact_json["data"]["sessionID"], sid);

        let wait_compact = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/session/{sid}/wait"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(wait_compact.status(), StatusCode::NO_CONTENT);

        // Verify `POST /api/session/{sid}/command` accepts Protocol `{ name, text }` and returns 204.
        let cmd_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/session/{sid}/command"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({ "name": "review", "text": "HEAD~1" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cmd_resp.status(), StatusCode::NO_CONTENT);

        let wait_cmd = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/session/{sid}/wait"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(wait_cmd.status(), StatusCode::NO_CONTENT);

        let msgs_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/session/{sid}/message"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(msgs_resp.status(), StatusCode::OK);
        let msgs_json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(msgs_resp.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        let arr = msgs_json["data"].as_array().unwrap();
        assert!(arr.iter().any(|m| m["type"] == "compaction"));
        assert_eq!(arr[0]["type"], "idle");
        assert_eq!(arr[1]["type"], "assistant");
        assert_eq!(arr[1]["content"][0]["text"], "Hello from pure Rust!");

        // Verify base64url cursor pagination preserves `"desc"` when `order` is omitted on `loadMore()`.
        let page1_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/session/{sid}/message?limit=2&order=desc"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let page1: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(page1_resp.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(page1["data"].as_array().unwrap().len(), 2);
        assert_eq!(page1["data"][0]["type"], "idle");
        assert_eq!(page1["data"][1]["type"], "assistant");
        let next_cursor = page1["cursor"]["next"].as_str().unwrap();

        let page2_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/session/{sid}/message?limit=2&cursor={next_cursor}"
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let page2: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(page2_resp.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(page2["data"].as_array().unwrap().len(), 2);
        assert_eq!(page2["data"][0]["type"], "user");

        state.shutdown_async().await;
    }

    #[tokio::test]
    async fn phase3_swarm_subagent_and_mobile_routes_work_end_to_end() {
        let dir = TempDir::new().unwrap();
        let workspace = dir.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();

        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();
        let cfg = PiguServerConfig {
            default_directory: workspace.clone(),
            home_dir: dir.path().join("home"),
            config_dir: dir.path().join("config"),
            memory_data_dir: dir.path().join("data"),
            advertised_urls: vec!["http://127.0.0.1:4096".into()],
            password: None,
            cors_origins: Vec::new(),
        };
        let state = PiguServerState::with_db(cfg, db);
        let app = build_standalone_router(state.clone());

        // 1. SubAgent RPC snapshot & setModel (both pure pigu.* and transitional opencode.*)
        let sub_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/rpc/pigu.subagent/snapshot")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({ "input": { "directory": workspace.display().to_string() } })
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sub_resp.status(), StatusCode::OK);
        let sub_json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(sub_resp.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(sub_json["output"]["roles"].as_array().unwrap().len() >= 2);

        // 2. Swarm RPC draft addMember + snapshot
        let swarm_add = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/rpc/opencode.swarm/addMember")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "input": {
                                "directory": workspace.display().to_string(),
                                "name": "reviewer",
                                "brief": "Audit API"
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(swarm_add.status(), StatusCode::OK);
        let swarm_json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(swarm_add.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(swarm_json["output"]["members"].as_array().unwrap().len(), 2);

        // 3. Mobile remotes sync (204) + create robot + simulate .help + import + delete (204)
        let rem_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/experimental/mobile/remotes")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "remotes": [{
                                "key": "srv_1",
                                "name": "GPU Node",
                                "url": "http://127.0.0.1:50158"
                            }]
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rem_resp.status(), StatusCode::NO_CONTENT);
        assert_eq!(state.remotes().unwrap().list().len(), 1);

        let create_bot = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/experimental/mobile/robots")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "name": "Pigu Bot",
                            "platform": "feishu",
                            "ownerID": "ou_owner",
                            "allowFrom": "ou_owner",
                            "feishu": { "appId": "cli_1", "appSecret": "sec_1" }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_bot.status(), StatusCode::OK);
        let bot_json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(create_bot.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        let bot_id = bot_json["data"]["id"].as_str().unwrap().to_owned();
        let migration_code = bot_json["data"]["migrationCode"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(migration_code.starts_with("AL-ROBOT-1."));

        let sim_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/experimental/mobile/simulate")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "robotId": bot_id,
                            "userId": "ou_owner",
                            "text": ".status"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sim_resp.status(), StatusCode::OK);
        let sim_json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(sim_resp.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(
            sim_json["data"]["cardMarkdowns"][0]
                .as_str()
                .unwrap()
                .contains("Pigu Bot")
        );

        let del_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri(format!("/api/experimental/mobile/robots/{bot_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_resp.status(), StatusCode::NO_CONTENT);

        // 4. Phase 4 SolidJS desktop compatibility routes (config, shells, plugins, integrations, credentials, usage)
        for uri in [
            "/api/config",
            "/api/config/shell",
            "/api/command",
            "/api/plugin",
            "/api/integration",
            "/api/credential",
            "/api/experimental/usage/limits",
            "/api/reference",
            "/api/shell",
        ] {
            let r = app
                .clone()
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::OK, "expected 200 OK for {uri}");
        }

        let key_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/integration/openai/connect/key")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({ "key": "sk-test-123", "label": "Work" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(key_resp.status(), StatusCode::NO_CONTENT);

        let creds_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/credential")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let creds_json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(creds_resp.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(creds_json["data"].as_array().unwrap().len(), 1);

        // 5. Unified Actor identity endpoint (`GET /api/actor`, `PUT /api/actor`)
        let actor_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/actor")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(actor_resp.status(), StatusCode::OK);
        let default_actor: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(actor_resp.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(default_actor["id"], "local");
        assert_eq!(default_actor["mode"], "local");
        assert_eq!(default_actor["authenticated"], false);

        let update_actor_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/actor")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "displayName": "Alice",
                            "workspaceName": "Field Ops"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(update_actor_resp.status(), StatusCode::OK);
        let updated_actor: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(update_actor_resp.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(updated_actor["displayName"], "Alice");
        assert_eq!(updated_actor["workspaceName"], "Field Ops");

        let reread_actor_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/actor")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let reread_actor: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(reread_actor_resp.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(reread_actor["displayName"], "Alice");
        assert_eq!(reread_actor["workspaceName"], "Field Ops");

        state.shutdown_async().await;
    }

    #[tokio::test]
    async fn standalone_router_serves_session_revert_and_fork_endpoints() {
        use pigu_providers::ProviderRegistry;
        use pigu_schema::session::{CreatedTime, SessionMessage};
        use pigu_tools::McpManager;

        let dir = TempDir::new().unwrap();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();
        let cfg = PiguServerConfig {
            default_directory: workspace.clone(),
            home_dir: dir.path().join("home"),
            config_dir: dir.path().join("config"),
            memory_data_dir: dir.path().join("data"),
            advertised_urls: vec!["http://127.0.0.1:4096".into()],
            password: None,
            cors_origins: Vec::new(),
        };
        let state = PiguServerState::with_engine_parts(
            cfg,
            db.clone(),
            ProviderRegistry::empty(),
            McpManager::new(),
            true,
        );
        let app = build_standalone_router(state.clone());

        let create_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/session")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({ "title": "Undo HTTP Test" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_resp.status(), StatusCode::OK);
        let created: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(create_resp.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        let session_id = created["data"]["id"].as_str().unwrap().to_owned();

        let m1 = pigu_db::generate_ascending_message_id();
        let m2 = pigu_db::generate_ascending_message_id();
        db.append_message(
            &session_id,
            &SessionMessage::User {
                id: m1.clone(),
                session_id: session_id.clone(),
                text: "first".into(),
                files: Vec::new(),
                agents: None,
                skills: None,
                metadata: None,
                time: CreatedTime { created: 10 },
            },
        )
        .unwrap();
        db.append_message(
            &session_id,
            &SessionMessage::User {
                id: m2.clone(),
                session_id: session_id.clone(),
                text: "second".into(),
                files: Vec::new(),
                agents: None,
                skills: None,
                metadata: None,
                time: CreatedTime { created: 20 },
            },
        )
        .unwrap();

        // 1. Fork before m2
        let fork_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/session/{session_id}/fork"))
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::json!({ "before": m2 }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(fork_resp.status(), StatusCode::OK);
        let forked: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(fork_resp.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        let fork_id = forked["data"]["id"].as_str().unwrap().to_owned();
        assert_eq!(forked["data"]["fork"]["sessionID"], session_id);
        let (fork_msgs, _) = db.list_messages(&fork_id, 10, 0, false).unwrap();
        assert_eq!(fork_msgs.len(), 1);

        // 2. Stage revert at m2
        let stage_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/session/{session_id}/revert/stage"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({ "messageID": m2 }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(stage_resp.status(), StatusCode::OK);
        let staged: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(stage_resp.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(staged["data"]["messageID"], m2);

        // 3. Clear (redo) revert
        let clear_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri(format!("/api/session/{session_id}/revert"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(clear_resp.status(), StatusCode::NO_CONTENT);
        assert!(
            db.get_session(&session_id)
                .unwrap()
                .unwrap()
                .revert
                .is_none()
        );

        // 4. Stage again & commit revert -> m2 truncated
        let restage_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/session/{session_id}/revert/stage"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({ "messageID": m2 }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(restage_resp.status(), StatusCode::OK);

        let commit_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/session/{session_id}/revert/commit"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(commit_resp.status(), StatusCode::NO_CONTENT);
        let (after_msgs, _) = db.list_messages(&session_id, 10, 0, false).unwrap();
        assert_eq!(after_msgs.len(), 1);
        assert_eq!(after_msgs[0].id(), m1);

        state.shutdown_async().await;
    }

    #[tokio::test]
    async fn sdk_custom_agent_callback_tool_and_openapi_end_to_end() {
        use std::collections::BTreeMap;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use pigu_providers::{
            ChatRequest, LlmProvider, ProviderRegistry, ProviderResult, StreamChunk,
        };
        use pigu_schema::event::event_types;
        use pigu_schema::provider::{
            ModelCapabilities, ModelCost, ModelInfo, ModelLimit, ProviderInfo, ProviderProtocol,
        };
        use pigu_tools::McpManager;
        use tokio::sync::mpsc;
        use tokio_util::sync::CancellationToken;

        struct ToolCallingProvider {
            step: AtomicUsize,
        }

        #[async_trait::async_trait]
        impl LlmProvider for ToolCallingProvider {
            async fn stream(
                &self,
                request: ChatRequest,
                tx: mpsc::Sender<ProviderResult<StreamChunk>>,
                _cancel: CancellationToken,
            ) -> ProviderResult<()> {
                let current = self.step.fetch_add(1, Ordering::SeqCst);
                if current == 0 {
                    assert!(
                        request.system.iter().any(|s| s.contains("SRE Persona")),
                        "missing custom agent prompt: {:?}",
                        request.system
                    );
                    assert!(
                        request
                            .system
                            .iter()
                            .any(|s| s.contains("Include tracking code")),
                        "missing per-session system prompt: {:?}",
                        request.system
                    );
                    assert!(
                        request.tools.iter().any(|t| t.name == "lookup_order"),
                        "missing SDK callback tool in LLM tool definitions"
                    );
                    let _ = tx
                        .send(Ok(StreamChunk::ToolCall {
                            id: "call_sdk_1".into(),
                            name: "lookup_order".into(),
                            arguments: serde_json::json!({ "orderId": "ORD-42" }),
                        }))
                        .await;
                    let _ = tx
                        .send(Ok(StreamChunk::Finish {
                            reason: "tool_calls".into(),
                        }))
                        .await;
                } else {
                    let tool_reply = request
                        .messages
                        .iter()
                        .find_map(|m| match m {
                            pigu_providers::ChatMessage::ToolResult { content, .. } => {
                                Some(content.clone())
                            }
                            _ => None,
                        })
                        .unwrap_or_default();
                    let _ = tx
                        .send(Ok(StreamChunk::TextDelta(format!(
                            "Order lookup result: {tool_reply}"
                        ))))
                        .await;
                    let _ = tx
                        .send(Ok(StreamChunk::Finish {
                            reason: "stop".into(),
                        }))
                        .await;
                }
                Ok(())
            }
        }

        let dir = TempDir::new().unwrap();
        let workspace = dir.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();

        let providers = ProviderRegistry::empty();
        let mut models = BTreeMap::new();
        models.insert(
            "sdk-mock".into(),
            ModelInfo {
                id: "sdk-mock".into(),
                provider_id: "mock".into(),
                name: "SDK Mock".into(),
                protocol: Some(ProviderProtocol::OpenAiChat),
                model_type: "chat".into(),
                limit: ModelLimit::default(),
                cost: ModelCost::default(),
                capabilities: ModelCapabilities::default(),
                variants: Vec::new(),
                status: "active".into(),
                base_url: None,
                modality: None,
            },
        );
        providers.register_override(
            ProviderInfo {
                id: "mock".into(),
                name: "Mock Provider".into(),
                source: "custom".into(),
                env: Vec::new(),
                base_url: None,
                available: true,
                binary_path: None,
                models,
            },
            Arc::new(ToolCallingProvider {
                step: AtomicUsize::new(0),
            }),
        );

        let cfg = PiguServerConfig {
            default_directory: workspace,
            home_dir: dir.path().join("home"),
            config_dir: dir.path().join("config"),
            memory_data_dir: dir.path().join("data"),
            advertised_urls: vec!["http://127.0.0.1:4096".into()],
            password: None,
            cors_origins: Vec::new(),
        };
        let state = PiguServerState::with_engine_parts(cfg, db, providers, McpManager::new(), true);
        let app = build_standalone_router(state.clone());

        // 1. OpenAPI spec endpoint
        let oa_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/openapi.json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(oa_resp.status(), StatusCode::OK);
        let oa_json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(oa_resp.into_body(), 256 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(oa_json["openapi"], "3.1.0");
        assert!(oa_json["paths"]["/api/sdk/tool"].is_object());
        assert!(oa_json["paths"]["/api/agent"]["post"].is_object());

        // 2. Register custom agent & verify built-in protection
        let reg_agent = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/agent")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "id": "ops-ai",
                            "name": "Ops Assistant",
                            "prompt": "SRE Persona: verify live data first."
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(reg_agent.status(), StatusCode::OK);

        let del_builtin = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri("/api/agent/pigu")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_builtin.status(), StatusCode::CONFLICT);

        // 3. Register cross-language SDK callback tool
        let reg_tool = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/sdk/tool")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "name": "lookup_order",
                            "description": "Look up order status by ID",
                            "ownerID": "sdk-client-1",
                            "parameters": {
                                "type": "object",
                                "properties": { "orderId": { "type": "string" } },
                                "required": ["orderId"]
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(reg_tool.status(), StatusCode::OK);

        // 4. Create session bound to custom agent + per-session system prompt
        let create_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/session")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "agent": "ops-ai",
                            "system": "Include tracking code in final response.",
                            "model": { "providerID": "mock", "id": "sdk-mock" }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_resp.status(), StatusCode::OK);
        let created: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(create_resp.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        let session_id = created["data"]["id"].as_str().unwrap().to_owned();

        // 5. Subscribe to event bus to simulate external SDK replying to sdk.tool.requested over HTTP
        let mut rx = state.engine().unwrap().bus().subscribe();
        let app_for_reply = app.clone();
        let reply_task = tokio::spawn(async move {
            while let Ok(ev) = rx.recv().await {
                if ev.event_type == event_types::SDK_TOOL_REQUESTED {
                    let call_id = ev.data["callID"].as_str().unwrap().to_owned();
                    let order_id = ev.data["input"]["orderId"].as_str().unwrap().to_owned();
                    let reply_resp = app_for_reply
                        .clone()
                        .oneshot(
                            Request::builder()
                                .method(Method::POST)
                                .uri(format!("/api/sdk/tool/call/{call_id}/reply"))
                                .header("content-type", "application/json")
                                .body(Body::from(
                                    serde_json::json!({
                                        "output": { "orderId": order_id, "status": "shipped", "tracking": "TRK-99" }
                                    })
                                    .to_string(),
                                ))
                                .unwrap(),
                        )
                        .await
                        .unwrap();
                    assert_eq!(reply_resp.status(), StatusCode::NO_CONTENT);
                    break;
                }
            }
        });

        // 6. Prompt and wait for full multi-step completion
        let prompt_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/session/{session_id}/prompt"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({ "text": "Where is ORD-42?" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(prompt_resp.status(), StatusCode::OK);

        let wait_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/session/{session_id}/wait"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(wait_resp.status(), StatusCode::NO_CONTENT);
        reply_task.await.unwrap();

        // 7. Verify final assistant message contains the external SDK tool output
        let msgs_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/session/{session_id}/message"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(msgs_resp.status(), StatusCode::OK);
        let msgs_json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(msgs_resp.into_body(), 128 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        let all_text = msgs_json.to_string();
        assert!(
            all_text.contains("TRK-99"),
            "missing tool output in history: {all_text}"
        );
        assert!(all_text.contains("shipped"));

        // 8. Owner cleanup & custom agent deletion
        let del_owner = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri("/api/sdk/tool?ownerID=sdk-client-1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_owner.status(), StatusCode::OK);

        let del_agent = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri("/api/agent/ops-ai")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_agent.status(), StatusCode::NO_CONTENT);

        state.shutdown_async().await;
    }

    #[tokio::test]
    async fn strangler_router_supports_fs_mkdir_and_remove() {
        let dir = TempDir::new().unwrap();
        let workspace = dir.path().join("docs");
        std::fs::create_dir_all(&workspace).unwrap();

        let cfg = PiguServerConfig {
            default_directory: workspace.clone(),
            home_dir: dir.path().join("home"),
            config_dir: dir.path().join("config"),
            memory_data_dir: dir.path().join("data"),
            advertised_urls: vec!["http://127.0.0.1:4096".into()],
            password: None,
            cors_origins: Vec::new(),
        };
        let app = build_strangler_router(PiguServerState::stateless(cfg));

        // 1. Create folder via POST /api/experimental/fs/mkdir
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/experimental/fs/mkdir?path=projects/q4")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(workspace.join("projects/q4").is_dir());

        // 2. Write a file inside the folder
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/experimental/fs/write?path=projects/q4/plan.md")
                    .body(Body::from("# Q4 Plan"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(workspace.join("projects/q4/plan.md").is_file());

        // 2b. Rename the file via POST /api/experimental/fs/rename
        let rename = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/experimental/fs/rename?from=projects/q4/plan.md&to=projects/q4/roadmap.md")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rename.status(), StatusCode::OK);
        assert!(!workspace.join("projects/q4/plan.md").exists());
        assert!(workspace.join("projects/q4/roadmap.md").is_file());

        // 2c. Renaming onto an existing path returns 409 Conflict
        std::fs::write(workspace.join("projects/q4/other.md"), "other").unwrap();
        let conflict = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/experimental/fs/rename?from=projects/q4/roadmap.md&to=projects/q4/other.md")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(conflict.status(), StatusCode::CONFLICT);

        // 3. Reject removing root or escaping path
        let bad = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri("/api/experimental/fs/remove?path=..")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

        // 4. Delete the whole non-empty directory via DELETE /api/experimental/fs/remove
        let del = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri("/api/experimental/fs/remove?path=projects")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del.status(), StatusCode::OK);
        assert!(!workspace.join("projects").exists());

        // 5. Removing again returns 404
        let missing = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri("/api/experimental/fs/remove?path=projects")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn standalone_router_enforces_cors_and_handles_options_preflight_before_auth() {
        let dir = TempDir::new().unwrap();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();
        let cfg = PiguServerConfig {
            default_directory: workspace,
            home_dir: dir.path().join("home"),
            config_dir: dir.path().join("config"),
            memory_data_dir: dir.path().join("data"),
            advertised_urls: vec!["http://127.0.0.1:4096".into()],
            password: Some("topsecret".into()),
            cors_origins: vec!["https://studio.example.test".into()],
        };
        let app = build_standalone_router(PiguServerState::with_db(cfg, db));

        // 1. OPTIONS preflight from loopback succeeds with 204 even without Basic Auth.
        let preflight = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::OPTIONS)
                    .uri("/api/info")
                    .header("origin", "http://127.0.0.1:14200")
                    .header(
                        "access-control-request-headers",
                        "authorization, content-type",
                    )
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(preflight.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            preflight
                .headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some("http://127.0.0.1:14200")
        );
        assert_eq!(
            preflight
                .headers()
                .get("access-control-allow-credentials")
                .and_then(|v| v.to_str().ok()),
            Some("true")
        );

        // 2. Unauthenticated request still gets 401 AND includes CORS headers for allowed origin.
        let unauth = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/info")
                    .header("origin", "https://studio.example.test")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            unauth
                .headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some("https://studio.example.test")
        );

        // 3. Untrusted origin and spoofed loopback prefix receive no Allow-Origin header.
        for bad_origin in ["https://evil.example", "http://127.0.0.1:80.evil.example"] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(Method::GET)
                        .uri("/global/health")
                        .header("origin", bad_origin)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            assert!(
                resp.headers().get("access-control-allow-origin").is_none(),
                "expected no CORS header for {bad_origin}"
            );
        }
    }
}
