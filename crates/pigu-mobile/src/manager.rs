//! `MobileManager`: robot CRUD, persistence, live 5-platform connector lifecycle, ACL,
//! dot-command execution, session prompt bridge, voice transcription, and `simulate_inbound`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use pigu_core::SessionEngine;
use pigu_db::SessionListFilter;
use pigu_providers::multimodal::{TranscribeRequest, transcribe_audio};
use pigu_schema::api::LocationRef;
use pigu_schema::event::event_types;
use pigu_schema::mobile::{
    CreateRobotPayload, FeishuQrBeginResponse, FeishuQrPollPayload, FeishuQrPollResponse,
    ImportRobotPayload, MobileConnectionState, MobilePlatformType, MobileRobotConfig,
    MobileRobotStatus, MobileRobotView, MobileSettings, MobileTranscribePayload,
    MobileTranscribeResponse, RemoteServerSyncPayload, SimulateInboundPayload,
    SimulateInboundResponse, SimulatedFileMeta, UpdateMobileSettingsPayload, UpdateRobotPayload,
    WeixinQrBeginResponse, WeixinQrPollPayload, WeixinQrPollResponse,
};
use pigu_schema::provider::ModelRef;
use pigu_schema::session::{
    AssistantContent, InboxDelivery, SessionCompactInput, SessionCreateInput, SessionMessage,
    SessionPromptInput, SessionUpdateInput,
};
use pigu_swarm::RemoteServerRegistry;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use uuid::Uuid;

use crate::commands::{MobileCommand, parse_mobile_input};
use crate::error::{MobileError, MobileResult};
use crate::migration::{
    decode_migration_code, encode_robot_migration_code, normalize_allow_from_with_owner,
    payload_to_robot_config, short_migration_code,
};
use crate::platforms::dingtalk::spawn_dingtalk_connector;
use crate::platforms::feishu::spawn_feishu_connector;
use crate::platforms::qqbot::spawn_qqbot_connector;
use crate::platforms::wecom::spawn_wecom_connector;
use crate::platforms::weixin::spawn_weixin_connector;
use crate::platforms::{
    ConnectorStatusCell, InboundAudio, InboundFile, InboundMessage, InboundTx, MobileCard,
    OutboundSink, RunningConnector,
};
use crate::qr::{feishu_qr_begin, feishu_qr_poll, weixin_qr_begin, weixin_qr_poll};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct LegacyMobileSettingsBlock {
    #[serde(default, rename = "preventSleep")]
    prevent_sleep: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedMobileStore {
    #[serde(default)]
    robots: Vec<MobileRobotConfig>,
    #[serde(default, rename = "preventSleep")]
    prevent_sleep: bool,
    #[serde(default, skip_serializing)]
    settings: Option<LegacyMobileSettingsBlock>,
}

impl PersistedMobileStore {
    fn normalize(mut self) -> Self {
        if !self.prevent_sleep
            && let Some(s) = &self.settings
        {
            self.prevent_sleep = s.prevent_sleep;
        }
        self.settings = None;
        self
    }
}

#[derive(Debug, Clone)]
struct ChatBinding {
    directory: String,
    session_id: Option<String>,
    verbose: bool,
}

/// Configuration for [`MobileManager`].
#[derive(Debug, Clone)]
pub struct MobileManagerConfig {
    /// Pigu data directory where `pigu-mobile-robots.json` is stored (`~/.local/share/pigu`).
    pub data_dir: PathBuf,
    /// Optional legacy data directory checked read-only on first load (`~/.local/share/opencode`).
    pub legacy_data_dir: Option<PathBuf>,
    /// Optional legacy config directory checked read-only on first load (`~/.config/opencode`).
    pub legacy_config_dir: Option<PathBuf>,
    /// Default workspace directory when a chat has not chosen a project yet.
    pub default_directory: PathBuf,
    /// Whether creating/updating enabled robots automatically opens external IM sockets.
    /// Set to `false` in tests to avoid live network calls.
    pub auto_connect: bool,
}

/// Shared pure-Rust Mobile Remote Bot runtime managing all 5 IM platforms.
#[derive(Clone)]
pub struct MobileManager {
    inner: Arc<MobileManagerInner>,
}

struct MobileManagerInner {
    config: MobileManagerConfig,
    auto_connect: AtomicBool,
    engine: SessionEngine,
    remotes: RemoteServerRegistry,
    http: reqwest::Client,
    store: RwLock<PersistedMobileStore>,
    connectors: Mutex<BTreeMap<String, RunningConnector>>,
    bindings: Mutex<BTreeMap<String, ChatBinding>>,
    inbound_tx: InboundTx,
    dispatcher_cancel: CancellationToken,
}

impl MobileManager {
    /// Constructs a new [`MobileManager`], loading persisted robots and spawning the inbound dispatcher.
    #[must_use]
    pub fn new(
        config: MobileManagerConfig,
        engine: SessionEngine,
        remotes: RemoteServerRegistry,
    ) -> Self {
        let auto_connect = AtomicBool::new(config.auto_connect);
        let initial_store = load_store(
            &config.data_dir,
            config.legacy_data_dir.as_deref(),
            config.legacy_config_dir.as_deref(),
        );
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(45))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let (inbound_tx, mut inbound_rx) = mpsc::channel::<InboundMessage>(256);
        let dispatcher_cancel = CancellationToken::new();

        let mgr = Self {
            inner: Arc::new(MobileManagerInner {
                config,
                auto_connect,
                engine,
                remotes,
                http,
                store: RwLock::new(initial_store),
                connectors: Mutex::new(BTreeMap::new()),
                bindings: Mutex::new(BTreeMap::new()),
                inbound_tx,
                dispatcher_cancel: dispatcher_cancel.clone(),
            }),
        };

        let mgr_task = mgr.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = dispatcher_cancel.cancelled() => break,
                    maybe_msg = inbound_rx.recv() => {
                        let Some(msg) = maybe_msg else {
                            break;
                        };
                        let handler_mgr = mgr_task.clone();
                        tokio::spawn(async move {
                            if let Err(err) = handler_mgr.handle_inbound(msg).await {
                                warn!(error = %err, "mobile inbound message handling failed");
                            }
                        });
                    }
                }
            }
        });

        mgr
    }

    /// Enables live external IM connections and starts all currently enabled robots.
    pub async fn enable_live_connectors(&self) {
        self.inner.auto_connect.store(true, Ordering::Relaxed);
        self.start_enabled_robots().await;
    }

    /// Starts live connectors for all currently enabled robots (when `auto_connect` is enabled).
    pub async fn start_enabled_robots(&self) {
        if !self.inner.auto_connect.load(Ordering::Relaxed) {
            return;
        }
        let robots = self.snapshot_robots();
        for robot in robots {
            if robot.enabled {
                self.start_connector(&robot).await;
            }
        }
    }

    /// Stops all live IM connectors and shuts down the inbound dispatcher cleanly.
    pub async fn shutdown_all(&self) {
        self.inner.dispatcher_cancel.cancel();
        let mut guard = self.inner.connectors.lock().await;
        for handle in guard.values() {
            handle.stop();
        }
        guard.clear();
    }

    /// Returns global mobile remote settings (`GET /api/experimental/mobile/settings`).
    pub async fn get_settings(&self) -> MobileSettings {
        let prevent_sleep = self.inner.store.read().is_ok_and(|s| s.prevent_sleep);
        let has_active = {
            let guard = self.inner.connectors.lock().await;
            guard
                .values()
                .any(|c| c.status.get().state == MobileConnectionState::Connected)
        };
        MobileSettings {
            prevent_sleep,
            active: prevent_sleep && has_active,
        }
    }

    /// Updates global mobile remote settings (`PATCH /api/experimental/mobile/settings`).
    pub async fn update_settings(
        &self,
        patch: &UpdateMobileSettingsPayload,
    ) -> MobileResult<MobileSettings> {
        if let Some(ps) = patch.prevent_sleep {
            let snapshot = {
                let mut guard =
                    self.inner.store.write().map_err(|_| {
                        MobileError::InvalidInput("mobile store lock poisoned".into())
                    })?;
                guard.prevent_sleep = ps;
                guard.clone()
            };
            persist_store(&self.inner.config.data_dir, &snapshot)?;
            self.emit_updated("settings");
        }
        Ok(self.get_settings().await)
    }

    /// Lists all configured mobile robots with live connection status and migration codes.
    pub async fn list_robots(&self) -> Vec<MobileRobotView> {
        let robots = self.snapshot_robots();
        let statuses = self.snapshot_statuses().await;
        robots
            .into_iter()
            .map(|cfg| {
                let status = statuses.get(&cfg.id).cloned().unwrap_or(MobileRobotStatus {
                    state: MobileConnectionState::Stopped,
                    error: None,
                });
                build_robot_view(cfg, status)
            })
            .collect()
    }

    /// Creates a new mobile robot and optionally connects it.
    pub async fn create_robot(&self, payload: CreateRobotPayload) -> MobileResult<MobileRobotView> {
        let name = payload.name.trim();
        if name.is_empty() {
            return Err(MobileError::InvalidInput("robot name is required".into()));
        }
        let now = now_ms();
        let owner_id = payload.owner_id.unwrap_or_default().trim().to_owned();
        let allow_from =
            normalize_allow_from_with_owner(&owner_id, payload.allow_from.as_deref().unwrap_or(""));
        let cfg = MobileRobotConfig {
            id: format!("bot_{}", Uuid::new_v4().simple()),
            name: name.to_owned(),
            platform: payload.platform,
            enabled: payload.enabled.unwrap_or(true),
            owner_id,
            allow_from,
            admin_from: payload
                .admin_from
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            user_names: None,
            feishu: payload.feishu,
            weixin: payload.weixin,
            dingtalk: payload.dingtalk,
            wecom: payload.wecom,
            qqbot: payload.qqbot,
            created_at: now,
            updated_at: now,
        };
        validate_robot_credentials(&cfg)?;

        let snapshot = {
            let mut guard = self
                .inner
                .store
                .write()
                .map_err(|_| MobileError::InvalidInput("mobile store lock poisoned".into()))?;
            guard.robots.push(cfg.clone());
            guard.clone()
        };
        persist_store(&self.inner.config.data_dir, &snapshot)?;

        if cfg.enabled && self.inner.auto_connect.load(Ordering::Relaxed) {
            self.start_connector(&cfg).await;
        }
        let status = self.status_for(&cfg.id).await;
        self.emit_updated("robot.created");
        Ok(build_robot_view(cfg, status))
    }

    /// Updates an existing mobile robot by ID and reconciles its live connector.
    pub async fn update_robot(
        &self,
        robot_id: &str,
        patch: UpdateRobotPayload,
    ) -> MobileResult<MobileRobotView> {
        let (updated, snapshot) = {
            let mut guard = self
                .inner
                .store
                .write()
                .map_err(|_| MobileError::InvalidInput("mobile store lock poisoned".into()))?;
            let robot = guard
                .robots
                .iter_mut()
                .find(|r| r.id == robot_id)
                .ok_or_else(|| MobileError::NotFound(format!("robot `{robot_id}`")))?;

            if let Some(name) = patch.name.filter(|s| !s.trim().is_empty()) {
                name.trim().clone_into(&mut robot.name);
            }
            if let Some(enabled) = patch.enabled {
                robot.enabled = enabled;
            }
            if let Some(owner) = patch.owner_id {
                owner.trim().clone_into(&mut robot.owner_id);
            }
            if let Some(allow) = patch.allow_from {
                robot.allow_from = normalize_allow_from_with_owner(&robot.owner_id, &allow);
            } else {
                robot.allow_from =
                    normalize_allow_from_with_owner(&robot.owner_id, &robot.allow_from);
            }
            if let Some(admin) = patch.admin_from {
                let clean = admin.trim();
                robot.admin_from = (!clean.is_empty()).then(|| clean.to_owned());
            }
            if let Some(f) = patch.feishu {
                robot.feishu = Some(f);
            }
            if let Some(w) = patch.weixin {
                robot.weixin = Some(w);
            }
            if let Some(d) = patch.dingtalk {
                robot.dingtalk = Some(d);
            }
            if let Some(w) = patch.wecom {
                robot.wecom = Some(w);
            }
            if let Some(q) = patch.qqbot {
                robot.qqbot = Some(q);
            }
            robot.updated_at = now_ms();
            validate_robot_credentials(robot)?;
            (robot.clone(), guard.clone())
        };
        persist_store(&self.inner.config.data_dir, &snapshot)?;

        if updated.enabled && self.inner.auto_connect.load(Ordering::Relaxed) {
            self.start_connector(&updated).await;
        } else {
            self.stop_connector(&updated.id).await;
        }
        let status = self.status_for(&updated.id).await;
        self.emit_updated("robot.updated");
        Ok(build_robot_view(updated, status))
    }

    /// Deletes a mobile robot by ID and stops its connector.
    pub async fn delete_robot(&self, robot_id: &str) -> MobileResult<()> {
        let snapshot = {
            let mut guard = self
                .inner
                .store
                .write()
                .map_err(|_| MobileError::InvalidInput("mobile store lock poisoned".into()))?;
            let before = guard.robots.len();
            guard.robots.retain(|r| r.id != robot_id);
            if guard.robots.len() == before {
                return Err(MobileError::NotFound(format!("robot `{robot_id}`")));
            }
            guard.clone()
        };
        persist_store(&self.inner.config.data_dir, &snapshot)?;
        self.stop_connector(robot_id).await;
        self.emit_updated("robot.deleted");
        Ok(())
    }

    /// Imports a robot from an `AL-ROBOT-1` or legacy `AL-FEISHU-1` migration code.
    pub async fn import_robot(
        &self,
        payload: &ImportRobotPayload,
    ) -> MobileResult<MobileRobotView> {
        let decoded = decode_migration_code(&payload.code)?;
        let now = now_ms();
        let cfg =
            payload_to_robot_config(&decoded, format!("bot_{}", Uuid::new_v4().simple()), now)?;
        validate_robot_credentials(&cfg)?;

        let snapshot = {
            let mut guard = self
                .inner
                .store
                .write()
                .map_err(|_| MobileError::InvalidInput("mobile store lock poisoned".into()))?;
            guard.robots.push(cfg.clone());
            guard.clone()
        };
        persist_store(&self.inner.config.data_dir, &snapshot)?;

        if cfg.enabled && self.inner.auto_connect.load(Ordering::Relaxed) {
            self.start_connector(&cfg).await;
        }
        let status = self.status_for(&cfg.id).await;
        self.emit_updated("robot.imported");
        Ok(build_robot_view(cfg, status))
    }

    /// Syncs the active desktop SSH remote server tunnels into the shared [`RemoteServerRegistry`].
    pub fn sync_remotes(&self, payload: RemoteServerSyncPayload) {
        self.inner.remotes.replace_all(payload.remotes);
        self.emit_updated("remotes.synced");
    }

    /// Begins Feishu/Lark QR registration flow.
    pub async fn feishu_qr_begin(&self) -> MobileResult<FeishuQrBeginResponse> {
        feishu_qr_begin(&self.inner.http, None).await
    }

    /// Polls Feishu/Lark QR registration status.
    pub async fn feishu_qr_poll(
        &self,
        payload: &FeishuQrPollPayload,
    ) -> MobileResult<FeishuQrPollResponse> {
        feishu_qr_poll(
            &self.inner.http,
            payload.device_code.trim(),
            payload.base_url.as_deref(),
        )
        .await
    }

    /// Begins Weixin `iLink` QR login flow.
    pub async fn weixin_qr_begin(&self) -> MobileResult<WeixinQrBeginResponse> {
        weixin_qr_begin(&self.inner.http, None).await
    }

    /// Polls Weixin `iLink` QR login status.
    pub async fn weixin_qr_poll(
        &self,
        payload: &WeixinQrPollPayload,
    ) -> MobileResult<WeixinQrPollResponse> {
        weixin_qr_poll(&self.inner.http, payload.qrcode_key.trim(), None).await
    }

    /// Transcribes base64-encoded audio using the configured voice-capable provider.
    pub async fn transcribe_audio(
        &self,
        payload: &MobileTranscribePayload,
    ) -> MobileResult<MobileTranscribeResponse> {
        let bytes = BASE64
            .decode(payload.audio_base64.trim())
            .map_err(|e| MobileError::InvalidInput(format!("invalid audioBase64: {e}")))?;
        if bytes.is_empty() {
            return Err(MobileError::InvalidInput("empty audio payload".into()));
        }
        let text = self
            .transcribe_bytes(
                bytes,
                &payload.mime_type,
                payload.file_name.as_deref().unwrap_or("voice.webm"),
            )
            .await?;
        Ok(MobileTranscribeResponse { text })
    }

    async fn transcribe_bytes(
        &self,
        audio_bytes: Vec<u8>,
        mime_type: &str,
        filename: &str,
    ) -> MobileResult<String> {
        let endpoint = self
            .inner
            .engine
            .providers()
            .resolve_voice_endpoint(None)
            .ok_or_else(|| {
                MobileError::Transport(
                    "No OpenAI-compatible provider configured for voice transcription".into(),
                )
            })?;
        let res = transcribe_audio(
            self.inner.engine.providers().http_client(),
            TranscribeRequest {
                base_url: &endpoint.base_url,
                api_key: &endpoint.api_key,
                model_id: "whisper-1",
                filename,
                mime_type,
                audio_bytes,
                language: None,
            },
        )
        .await?;
        Ok(res.text)
    }

    /// Executes the full inbound pipeline synchronously against a capture sink for testing/diagnostics.
    pub async fn simulate_inbound(
        &self,
        payload: SimulateInboundPayload,
    ) -> MobileResult<SimulateInboundResponse> {
        let robot = self
            .get_robot(&payload.robot_id)
            .ok_or_else(|| MobileError::NotFound(format!("robot `{}`", payload.robot_id)))?;
        let chat_id = payload
            .chat_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| payload.user_id.clone());
        let user_name = payload
            .user_name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| payload.user_id.clone());

        let mut audio_attachments = Vec::new();
        if let Some(b64) = payload.audio_base64.filter(|s| !s.trim().is_empty()) {
            let data = BASE64
                .decode(b64.trim())
                .map_err(|e| MobileError::InvalidInput(format!("invalid audioBase64: {e}")))?;
            audio_attachments.push(InboundAudio {
                data,
                mime_type: payload
                    .audio_mime_type
                    .unwrap_or_else(|| "audio/webm".to_owned()),
                file_name: payload
                    .audio_file_name
                    .unwrap_or_else(|| "voice.webm".to_owned()),
            });
        }

        let mut file_attachments = Vec::new();
        if let Some(b64) = payload.file_base64.filter(|s| !s.trim().is_empty()) {
            let data = BASE64
                .decode(b64.trim())
                .map_err(|e| MobileError::InvalidInput(format!("invalid fileBase64: {e}")))?;
            file_attachments.push(InboundFile {
                data,
                mime_type: payload
                    .file_mime_type
                    .unwrap_or_else(|| "application/octet-stream".to_owned()),
                file_name: payload
                    .file_name
                    .unwrap_or_else(|| "attachment.bin".to_owned()),
            });
        }

        let sink = Arc::new(CaptureSink::default());
        let msg = InboundMessage {
            robot_id: robot.id.clone(),
            platform: robot.platform,
            session_key: format!("{}:{}:{chat_id}", robot.platform.as_str(), robot.id),
            message_id: format!("sim_{}", Uuid::new_v4().simple()),
            user_id: payload.user_id,
            user_name,
            chat_id,
            text: payload.text,
            audio_attachments,
            file_attachments,
            sink: sink.clone(),
        };

        self.handle_inbound(msg).await?;
        Ok(sink.snapshot_response().await)
    }

    /// Processes a single normalized inbound message (ACL -> optional transcription -> dot-command or prompt).
    pub async fn handle_inbound(&self, msg: InboundMessage) -> MobileResult<()> {
        let Some(robot) = self.get_robot(&msg.robot_id) else {
            return Err(MobileError::NotFound(format!("robot `{}`", msg.robot_id)));
        };

        if !is_user_allowed(&robot, &msg.user_id) {
            let card = MobileCard::new(
                "未授权访问",
                format!(
                    "当前用户 `{}` 不在机器人 **{}** 的白名单中。\n\n管理员可在已授权会话发送：`.access add {}`",
                    msg.user_id, robot.name, msg.user_id
                ),
            );
            msg.sink.send_card(&card).await?;
            return Ok(());
        }

        // Resolve voice note if text is empty.
        let mut text = msg.text.trim().to_owned();
        if text.is_empty()
            && let Some(audio) = msg.audio_attachments.first()
        {
            match self
                .transcribe_bytes(audio.data.clone(), &audio.mime_type, &audio.file_name)
                .await
            {
                Ok(transcribed) if !transcribed.trim().is_empty() => {
                    transcribed.trim().clone_into(&mut text);
                }
                Ok(_) => {
                    msg.sink.send_text("未识别到有效语音内容。").await?;
                    return Ok(());
                }
                Err(err) => {
                    msg.sink.send_text(&format!("语音转写失败：{err}")).await?;
                    return Ok(());
                }
            }
        }

        if text.is_empty() && msg.file_attachments.is_empty() {
            return Ok(());
        }

        let command = parse_mobile_input(&text);
        match command {
            MobileCommand::Help => {
                msg.sink.send_card(&build_help_card(&robot)).await?;
            }
            MobileCommand::Status => {
                let binding = self.get_or_init_binding(&msg.session_key).await;
                let remotes = self.inner.remotes.list();
                let card = MobileCard::new(
                    format!("Pigu 状态 · {}", robot.name),
                    format!(
                        "- **平台**: `{}`\n- **工作目录**: `{}`\n- **当前会话**: `{}`\n- **已连 SSH 远程节点**: {}\n- **进度输出**: {}",
                        robot.platform.as_str(),
                        binding.directory,
                        binding.session_id.as_deref().unwrap_or("(未创建)"),
                        remotes.len(),
                        if binding.verbose { "详细" } else { "简洁" },
                    ),
                );
                msg.sink.send_card(&card).await?;
            }
            MobileCommand::Whoami => {
                let role = user_role_label(&robot, &msg.user_id);
                let card = MobileCard::new(
                    "身份信息",
                    format!(
                        "- **User ID**: `{}`\n- **名称**: {}\n- **角色**: `{role}`\n- **Chat ID**: `{}`",
                        msg.user_id, msg.user_name, msg.chat_id
                    ),
                );
                msg.sink.send_card(&card).await?;
            }
            MobileCommand::Access { sub, arg } => {
                self.handle_access_command(&robot, &msg, &sub, &arg).await?;
            }
            MobileCommand::Project { sub, arg } => {
                self.handle_project_command(&msg, &sub, &arg).await?;
            }
            MobileCommand::Chat { sub, arg } => {
                self.handle_chat_command(&msg, &sub, &arg).await?;
            }
            MobileCommand::Model { sub, arg } => {
                self.handle_model_command(&msg, &sub, &arg).await?;
            }
            MobileCommand::Shell { command } => {
                self.handle_shell_command(&msg, &command).await?;
            }
            MobileCommand::Stop => {
                let binding = self.get_or_init_binding(&msg.session_key).await;
                if let Some(sid) = binding.session_id {
                    let _ = self.inner.engine.interrupt(&sid).await;
                    msg.sink.send_text(&format!("已中断会话 `{sid}`。")).await?;
                } else {
                    msg.sink.send_text("当前没有运行中的会话。").await?;
                }
            }
            MobileCommand::Skip => {
                let binding = self.get_or_init_binding(&msg.session_key).await;
                if let Some(sid) = binding.session_id {
                    let mut cancelled = 0usize;
                    if let Ok(items) = self.inner.engine.list_inbox(&sid) {
                        for item in items {
                            if self.inner.engine.cancel_inbox(&sid, &item.id).is_ok() {
                                cancelled += 1;
                            }
                        }
                    }
                    msg.sink
                        .send_text(&format!("已跳过 {cancelled} 条待执行队列消息。"))
                        .await?;
                } else {
                    msg.sink.send_text("当前没有活跃会话。").await?;
                }
            }
            MobileCommand::Steer { text } => {
                if text.is_empty() {
                    msg.sink.send_text("用法：`.steer <插话指令>`").await?;
                } else {
                    let sid = self.ensure_session(&msg.session_key).await?;
                    self.inner
                        .engine
                        .prompt(
                            &sid,
                            SessionPromptInput {
                                text,
                                delivery: InboxDelivery::Steer,
                                resume: true,
                                ..SessionPromptInput::default()
                            },
                        )
                        .await?;
                    msg.sink.send_text("已将引导指令插入当前会话。").await?;
                }
            }
            MobileCommand::Log { arg } => {
                let verbose = self.toggle_verbose(&msg.session_key, &arg).await;
                msg.sink
                    .send_text(if verbose {
                        "已开启详细进度推送。"
                    } else {
                        "已切换为简洁进度推送。"
                    })
                    .await?;
            }
            MobileCommand::SendFile { path } => {
                self.handle_send_file_command(&msg, &path).await?;
            }
            MobileCommand::Prompt { text } => {
                self.handle_prompt(&msg, &text).await?;
            }
        }
        Ok(())
    }

    async fn handle_access_command(
        &self,
        robot: &MobileRobotConfig,
        msg: &InboundMessage,
        sub: &str,
        arg: &str,
    ) -> MobileResult<()> {
        match sub {
            "whoami" => {
                let role = user_role_label(robot, &msg.user_id);
                msg.sink
                    .send_text(&format!("User `{}` ({role})", msg.user_id))
                    .await?;
            }
            "list" | "ls" => {
                let card = MobileCard::new(
                    "访问控制白名单",
                    format!(
                        "- **Owner**: `{}`\n- **AllowFrom**: `{}`\n- **AdminFrom**: `{}`",
                        if robot.owner_id.is_empty() {
                            "(未设置)"
                        } else {
                            &robot.owner_id
                        },
                        if robot.allow_from.is_empty() {
                            "(空)"
                        } else {
                            &robot.allow_from
                        },
                        robot.admin_from.as_deref().unwrap_or("(无)")
                    ),
                );
                msg.sink.send_card(&card).await?;
            }
            "add" | "remove" | "rm" => {
                if !is_user_admin(robot, &msg.user_id) {
                    msg.sink
                        .send_text("仅 Owner 或管理员可修改白名单。")
                        .await?;
                    return Ok(());
                }
                let target = arg.trim();
                if target.is_empty() {
                    msg.sink
                        .send_text(&format!("用法：`.access {sub} <userId>`"))
                        .await?;
                    return Ok(());
                }
                let next_allow = if sub == "add" {
                    if robot.allow_from.trim() == "*" {
                        "*".to_owned()
                    } else if robot.allow_from.trim().is_empty() {
                        normalize_allow_from_with_owner(&robot.owner_id, target)
                    } else {
                        normalize_allow_from_with_owner(
                            &robot.owner_id,
                            &format!("{},{target}", robot.allow_from),
                        )
                    }
                } else {
                    let kept: Vec<&str> = robot
                        .allow_from
                        .split(',')
                        .map(str::trim)
                        .filter(|id| !id.is_empty() && !id.eq_ignore_ascii_case(target))
                        .collect();
                    normalize_allow_from_with_owner(&robot.owner_id, &kept.join(","))
                };
                self.update_robot(
                    &robot.id,
                    UpdateRobotPayload {
                        allow_from: Some(next_allow.clone()),
                        ..UpdateRobotPayload::default()
                    },
                )
                .await?;
                msg.sink
                    .send_text(&format!("白名单已更新：`{next_allow}`"))
                    .await?;
            }
            _ => {
                msg.sink
                    .send_text("用法：`.access list | add <userId> | remove <userId> | whoami`")
                    .await?;
            }
        }
        Ok(())
    }

    async fn handle_project_command(
        &self,
        msg: &InboundMessage,
        sub: &str,
        arg: &str,
    ) -> MobileResult<()> {
        let projects = self
            .inner
            .engine
            .db()
            .list_projects(false)
            .unwrap_or_default();
        let remotes = self.inner.remotes.list();
        match sub {
            "list" | "ls" => {
                let mut lines = Vec::new();
                let binding = self.get_or_init_binding(&msg.session_key).await;
                lines.push(format!("**当前目录**: `{}`\n", binding.directory));
                if projects.is_empty() {
                    lines.push(
                        "_暂无已注册项目，可直接 `.project switch /path/to/dir` 切换。_".into(),
                    );
                } else {
                    for (idx, proj) in projects.iter().enumerate() {
                        let marker = if proj.canonical == binding.directory {
                            " (当前)"
                        } else {
                            ""
                        };
                        let name = proj.name.as_deref().unwrap_or(&proj.canonical);
                        lines.push(format!(
                            "{}. **{}** `{}`{marker}",
                            idx + 1,
                            name,
                            proj.canonical
                        ));
                    }
                }
                if !remotes.is_empty() {
                    lines.push("\n**已连接 SSH 远程主机**:".into());
                    for r in &remotes {
                        lines.push(format!("- `{}` ({})", r.name, r.key));
                    }
                }
                msg.sink
                    .send_card(&MobileCard::new("项目列表", lines.join("\n")))
                    .await?;
            }
            "switch" | "use" | "new" => {
                let target = arg.trim();
                if target.is_empty() {
                    msg.sink
                        .send_text("用法：`.project switch <编号或路径>`")
                        .await?;
                    return Ok(());
                }
                let resolved_dir = if let Ok(index) = target.parse::<usize>()
                    && index >= 1
                    && index <= projects.len()
                {
                    projects[index - 1].canonical.clone()
                } else if let Some(found) = projects.iter().find(|p| {
                    p.name
                        .as_deref()
                        .is_some_and(|n| n.eq_ignore_ascii_case(target))
                        || p.canonical == target
                }) {
                    found.canonical.clone()
                } else {
                    target.to_owned()
                };
                {
                    let mut guard = self.inner.bindings.lock().await;
                    let entry =
                        guard
                            .entry(msg.session_key.clone())
                            .or_insert_with(|| ChatBinding {
                                directory: resolved_dir.clone(),
                                session_id: None,
                                verbose: false,
                            });
                    entry.directory.clone_from(&resolved_dir);
                    entry.session_id = None;
                }
                msg.sink
                    .send_card(&MobileCard::new(
                        "已切换项目",
                        format!("当前工作目录：`{resolved_dir}`"),
                    ))
                    .await?;
            }
            _ => {
                msg.sink
                    .send_text("用法：`.project list | switch <编号或路径>`")
                    .await?;
            }
        }
        Ok(())
    }

    async fn handle_chat_command(
        &self,
        msg: &InboundMessage,
        sub: &str,
        arg: &str,
    ) -> MobileResult<()> {
        let binding = self.get_or_init_binding(&msg.session_key).await;
        match sub {
            "new" => {
                let title = (!arg.trim().is_empty()).then(|| arg.trim().to_owned());
                let created = self.inner.engine.create_session(&SessionCreateInput {
                    location: Some(LocationRef {
                        directory: binding.directory.clone(),
                    }),
                    title,
                    ..SessionCreateInput::default()
                })?;
                self.set_binding_session(&msg.session_key, Some(created.id.clone()))
                    .await;
                msg.sink
                    .send_card(&MobileCard::new(
                        "已新建会话",
                        format!(
                            "- **ID**: `{}`\n- **目录**: `{}`",
                            created.id, binding.directory
                        ),
                    ))
                    .await?;
            }
            "list" | "ls" => {
                let (sessions, _) = self.inner.engine.list_sessions(&SessionListFilter {
                    roots_only: true,
                    limit: 10,
                    ..SessionListFilter::default()
                })?;
                if sessions.is_empty() {
                    msg.sink
                        .send_card(&MobileCard::new("会话列表", "当前项目暂无会话。"))
                        .await?;
                } else {
                    let lines: Vec<String> = sessions
                        .iter()
                        .enumerate()
                        .map(|(i, s)| {
                            let mark = if binding.session_id.as_deref() == Some(s.id.as_str()) {
                                " (当前)"
                            } else {
                                ""
                            };
                            let title = s
                                .title
                                .as_deref()
                                .filter(|t| !t.is_empty())
                                .unwrap_or("未命名");
                            format!("{}. **{}** (`{}`){mark}", i + 1, title, s.id)
                        })
                        .collect();
                    msg.sink
                        .send_card(&MobileCard::new("会话列表", lines.join("\n")))
                        .await?;
                }
            }
            "switch" | "use" => {
                let target = arg.trim();
                if target.is_empty() {
                    msg.sink
                        .send_text("用法：`.chat switch <编号或会话ID>`")
                        .await?;
                    return Ok(());
                }
                let (sessions, _) = self.inner.engine.list_sessions(&SessionListFilter {
                    roots_only: true,
                    limit: 20,
                    ..SessionListFilter::default()
                })?;
                let chosen_id = if let Ok(idx) = target.parse::<usize>()
                    && idx >= 1
                    && idx <= sessions.len()
                {
                    sessions[idx - 1].id.clone()
                } else {
                    target.to_owned()
                };
                let info = self.inner.engine.get_session(&chosen_id)?;
                self.set_binding_session(&msg.session_key, Some(info.id.clone()))
                    .await;
                let title = info
                    .title
                    .as_deref()
                    .filter(|t| !t.is_empty())
                    .unwrap_or("未命名");
                msg.sink
                    .send_text(&format!("已切换到会话 `{}`（{title}）。", info.id))
                    .await?;
            }
            "history" => {
                let Some(sid) = binding.session_id else {
                    msg.sink.send_text("当前还没有活跃会话。").await?;
                    return Ok(());
                };
                let (messages, _) = self.inner.engine.list_messages(&sid, 10, 0, true)?;
                let mut lines = Vec::new();
                for m in messages.into_iter().rev() {
                    match m {
                        SessionMessage::User { text, .. } => {
                            lines.push(format!("**You**: {}", truncate_preview(&text, 160)));
                        }
                        SessionMessage::Assistant { content, .. } => {
                            let text: String = content
                                .into_iter()
                                .filter_map(|c| match c {
                                    AssistantContent::Text { text, .. } => Some(text),
                                    _ => None,
                                })
                                .collect::<Vec<_>>()
                                .join("\n");
                            if !text.is_empty() {
                                lines.push(format!("**Pigu**: {}", truncate_preview(&text, 200)));
                            }
                        }
                        _ => {}
                    }
                }
                msg.sink
                    .send_card(&MobileCard::new(
                        "最近对话记录",
                        if lines.is_empty() {
                            "暂无消息。".into()
                        } else {
                            lines.join("\n\n")
                        },
                    ))
                    .await?;
            }
            "name" | "rename" => {
                let Some(sid) = binding.session_id else {
                    msg.sink.send_text("当前还没有活跃会话。").await?;
                    return Ok(());
                };
                if arg.trim().is_empty() {
                    msg.sink.send_text("用法：`.chat name <新标题>`").await?;
                    return Ok(());
                }
                self.inner.engine.update_session(
                    &sid,
                    &SessionUpdateInput {
                        title: Some(arg.trim().to_owned()),
                        ..SessionUpdateInput::default()
                    },
                )?;
                msg.sink
                    .send_text(&format!("会话已重命名为「{}」。", arg.trim()))
                    .await?;
            }
            "compact" => {
                let Some(sid) = binding.session_id else {
                    msg.sink.send_text("当前还没有活跃会话。").await?;
                    return Ok(());
                };
                self.inner
                    .engine
                    .compact(&sid, SessionCompactInput::default())
                    .await?;
                msg.sink.send_text("已触发上下文压缩。").await?;
            }
            "delete" | "rm" => {
                let Some(sid) = binding.session_id else {
                    msg.sink.send_text("当前还没有活跃会话。").await?;
                    return Ok(());
                };
                self.inner.engine.remove_session(&sid).await?;
                self.set_binding_session(&msg.session_key, None).await;
                msg.sink.send_text(&format!("已删除会话 `{sid}`。")).await?;
            }
            "undo" => {
                msg.sink
                    .send_text("当前版本请使用 `.chat new` 开启新分支或在桌面端执行撤销。")
                    .await?;
            }
            _ => {
                msg.sink
                    .send_text("用法：`.chat list | new | switch <id> | history | name <标题> | compact | delete`")
                    .await?;
            }
        }
        Ok(())
    }

    async fn handle_model_command(
        &self,
        msg: &InboundMessage,
        sub: &str,
        arg: &str,
    ) -> MobileResult<()> {
        match sub {
            "list" | "ls" => {
                let providers = self.inner.engine.providers().list_providers();
                let mut lines = Vec::new();
                for p in providers.iter().take(12) {
                    let sample: Vec<&str> = p.models.keys().take(4).map(String::as_str).collect();
                    lines.push(format!(
                        "- **{}** (`{}`): {}",
                        p.name,
                        p.id,
                        if sample.is_empty() {
                            "(default)".into()
                        } else {
                            sample.join(", ")
                        }
                    ));
                }
                msg.sink
                    .send_card(&MobileCard::new(
                        "可用模型厂商",
                        if lines.is_empty() {
                            "暂无已配置模型厂商。".into()
                        } else {
                            lines.join("\n")
                        },
                    ))
                    .await?;
            }
            "switch" | "use" | "set" => {
                let spec = arg.trim();
                let Some((provider_id, model_id)) = spec.split_once('/') else {
                    msg.sink
                        .send_text("用法：`.model switch <providerID>/<modelID>`")
                        .await?;
                    return Ok(());
                };
                let sid = self.ensure_session(&msg.session_key).await?;
                self.inner.engine.switch_model(
                    &sid,
                    &ModelRef {
                        provider_id: provider_id.trim().to_owned(),
                        id: model_id.trim().to_owned(),
                        variant: None,
                    },
                )?;
                msg.sink
                    .send_text(&format!(
                        "已切换模型为 `{}/{}`。",
                        provider_id.trim(),
                        model_id.trim()
                    ))
                    .await?;
            }
            "effort" => {
                let sid = self.ensure_session(&msg.session_key).await?;
                let info = self.inner.engine.get_session(&sid)?;
                if let Some(mut m) = info.model {
                    let clean = arg.trim();
                    m.variant = (!clean.is_empty() && clean != "default").then(|| clean.to_owned());
                    self.inner.engine.switch_model(&sid, &m)?;
                    msg.sink
                        .send_text(&format!(
                            "已更新思考强度档位：`{}`",
                            m.variant.as_deref().unwrap_or("default")
                        ))
                        .await?;
                } else {
                    msg.sink.send_text("当前会话尚未绑定具体模型。").await?;
                }
            }
            _ => {
                msg.sink
                    .send_text("用法：`.model list | switch <provider/model> | effort <档位>`")
                    .await?;
            }
        }
        Ok(())
    }

    async fn handle_shell_command(&self, msg: &InboundMessage, command: &str) -> MobileResult<()> {
        let cmd = command.trim();
        if cmd.is_empty() {
            msg.sink.send_text("用法：`.sh <命令>`").await?;
            return Ok(());
        }
        let sid = self.ensure_session(&msg.session_key).await?;
        let shell_msg = self
            .inner
            .engine
            .run_direct_shell(&sid, None, cmd.to_owned())
            .await?;
        let body = match shell_msg {
            SessionMessage::Shell {
                output, exit_code, ..
            } => {
                let code = exit_code.map_or_else(|| "?".to_owned(), |c| c.to_string());
                let text = SessionMessage::shell_output_text(&output);
                format!(
                    "Exit `{code}`\n```text\n{}\n```",
                    truncate_preview(&text, 2500)
                )
            }
            _ => "命令已执行。".to_owned(),
        };
        msg.sink
            .send_card(&MobileCard::new(format!("Shell · `{cmd}`"), body))
            .await?;
        Ok(())
    }

    async fn handle_send_file_command(
        &self,
        msg: &InboundMessage,
        rel_path: &str,
    ) -> MobileResult<()> {
        let target = rel_path.trim();
        if target.is_empty() {
            msg.sink.send_text("用法：`.send <文件路径>`").await?;
            return Ok(());
        }
        let binding = self.get_or_init_binding(&msg.session_key).await;
        let base = Path::new(&binding.directory);
        let full = if Path::new(target).is_absolute() {
            PathBuf::from(target)
        } else {
            base.join(target)
        };
        let bytes = tokio::fs::read(&full).await.map_err(|e| {
            MobileError::InvalidInput(format!("无法读取文件 `{}`: {e}", full.display()))
        })?;
        let file_name = full
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("file.bin");
        msg.sink
            .send_file(file_name, "application/octet-stream", &bytes)
            .await?;
        Ok(())
    }

    async fn handle_prompt(&self, msg: &InboundMessage, text: &str) -> MobileResult<()> {
        let sid = self.ensure_session(&msg.session_key).await?;
        let prompt_text = if msg.file_attachments.is_empty() {
            text.to_owned()
        } else {
            let names: Vec<&str> = msg
                .file_attachments
                .iter()
                .map(|f| f.file_name.as_str())
                .collect();
            format!("{text}\n\n[Attachments: {}]", names.join(", "))
        };

        let _ = msg.sink.send_progress("正在思考...").await;
        self.inner
            .engine
            .prompt(
                &sid,
                SessionPromptInput {
                    text: prompt_text,
                    resume: true,
                    ..SessionPromptInput::default()
                },
            )
            .await?;
        self.inner.engine.wait(&sid).await?;

        let (messages, _) = self.inner.engine.list_messages(&sid, 20, 0, true)?;
        let reply = extract_latest_assistant_reply(&messages);
        msg.sink.send_card(&MobileCard::new("Pigu", reply)).await?;
        Ok(())
    }

    async fn get_or_init_binding(&self, session_key: &str) -> ChatBinding {
        let mut guard = self.inner.bindings.lock().await;
        guard
            .entry(session_key.to_owned())
            .or_insert_with(|| ChatBinding {
                directory: self.inner.config.default_directory.display().to_string(),
                session_id: None,
                verbose: false,
            })
            .clone()
    }

    async fn set_binding_session(&self, session_key: &str, session_id: Option<String>) {
        let mut guard = self.inner.bindings.lock().await;
        let entry = guard
            .entry(session_key.to_owned())
            .or_insert_with(|| ChatBinding {
                directory: self.inner.config.default_directory.display().to_string(),
                session_id: None,
                verbose: false,
            });
        entry.session_id = session_id;
    }

    async fn toggle_verbose(&self, session_key: &str, arg: &str) -> bool {
        let mut guard = self.inner.bindings.lock().await;
        let entry = guard
            .entry(session_key.to_owned())
            .or_insert_with(|| ChatBinding {
                directory: self.inner.config.default_directory.display().to_string(),
                session_id: None,
                verbose: false,
            });
        entry.verbose = match arg.trim().to_ascii_lowercase().as_str() {
            "verbose" | "on" | "true" | "1" => true,
            "quiet" | "normal" | "off" | "false" | "0" => false,
            _ => !entry.verbose,
        };
        entry.verbose
    }

    async fn ensure_session(&self, session_key: &str) -> MobileResult<String> {
        let binding = self.get_or_init_binding(session_key).await;
        if let Some(sid) = binding.session_id
            && self.inner.engine.get_session(&sid).is_ok()
        {
            return Ok(sid);
        }
        let created = self.inner.engine.create_session(&SessionCreateInput {
            location: Some(LocationRef {
                directory: binding.directory,
            }),
            title: Some("Mobile Session".to_owned()),
            ..SessionCreateInput::default()
        })?;
        self.set_binding_session(session_key, Some(created.id.clone()))
            .await;
        Ok(created.id)
    }

    async fn start_connector(&self, robot: &MobileRobotConfig) {
        self.stop_connector(&robot.id).await;
        let cancel = CancellationToken::new();
        let status = ConnectorStatusCell::new();
        let tx = self.inner.inbound_tx.clone();
        let http = self.inner.http.clone();

        match robot.platform {
            MobilePlatformType::Feishu | MobilePlatformType::Lark => {
                if let Some(creds) = robot.feishu.clone() {
                    spawn_feishu_connector(
                        robot.id.clone(),
                        robot.platform,
                        creds,
                        http,
                        tx,
                        status.clone(),
                        cancel.clone(),
                    );
                }
            }
            MobilePlatformType::Weixin => {
                if let Some(creds) = robot.weixin.clone() {
                    spawn_weixin_connector(
                        robot.id.clone(),
                        creds,
                        http,
                        tx,
                        status.clone(),
                        cancel.clone(),
                    );
                }
            }
            MobilePlatformType::Dingtalk => {
                if let Some(creds) = robot.dingtalk.clone() {
                    spawn_dingtalk_connector(
                        robot.id.clone(),
                        creds,
                        http,
                        tx,
                        status.clone(),
                        cancel.clone(),
                    );
                }
            }
            MobilePlatformType::Wecom => {
                if let Some(creds) = robot.wecom.clone() {
                    spawn_wecom_connector(
                        robot.id.clone(),
                        creds,
                        tx,
                        status.clone(),
                        cancel.clone(),
                    );
                }
            }
            MobilePlatformType::Qqbot => {
                if let Some(creds) = robot.qqbot.clone() {
                    spawn_qqbot_connector(
                        robot.id.clone(),
                        creds,
                        http,
                        tx,
                        status.clone(),
                        cancel.clone(),
                    );
                }
            }
        }

        info!(robot_id = %robot.id, platform = robot.platform.as_str(), "started pigu mobile connector");
        let mut guard = self.inner.connectors.lock().await;
        guard.insert(robot.id.clone(), RunningConnector { cancel, status });
    }

    async fn stop_connector(&self, robot_id: &str) {
        let mut guard = self.inner.connectors.lock().await;
        if let Some(existing) = guard.remove(robot_id) {
            existing.stop();
        }
    }

    fn snapshot_robots(&self) -> Vec<MobileRobotConfig> {
        self.inner
            .store
            .read()
            .map(|s| s.robots.clone())
            .unwrap_or_default()
    }

    fn get_robot(&self, robot_id: &str) -> Option<MobileRobotConfig> {
        self.inner
            .store
            .read()
            .ok()
            .and_then(|s| s.robots.iter().find(|r| r.id == robot_id).cloned())
    }

    async fn snapshot_statuses(&self) -> BTreeMap<String, MobileRobotStatus> {
        let guard = self.inner.connectors.lock().await;
        guard
            .iter()
            .map(|(k, v)| (k.clone(), v.status.get()))
            .collect()
    }

    async fn status_for(&self, robot_id: &str) -> MobileRobotStatus {
        let guard = self.inner.connectors.lock().await;
        guard.get(robot_id).map_or(
            MobileRobotStatus {
                state: MobileConnectionState::Stopped,
                error: None,
            },
            |h| h.status.get(),
        )
    }

    fn emit_updated(&self, reason: &str) {
        self.inner.engine.bus().publish(
            event_types::MOBILE_UPDATED,
            None,
            json!({ "reason": reason }),
        );
    }
}

#[derive(Default)]
struct CaptureSink {
    state: Mutex<SimulateInboundResponse>,
}

impl CaptureSink {
    async fn snapshot_response(&self) -> SimulateInboundResponse {
        self.state.lock().await.clone()
    }
}

#[async_trait]
impl OutboundSink for CaptureSink {
    async fn send_card(&self, card: &MobileCard) -> MobileResult<()> {
        let mut guard = self.state.lock().await;
        guard.card_titles.push(card.title.clone());
        guard.card_markdowns.push(card.render_markdown());
        Ok(())
    }

    async fn send_text(&self, text: &str) -> MobileResult<()> {
        let mut guard = self.state.lock().await;
        guard.texts.push(text.to_owned());
        Ok(())
    }

    async fn send_progress(&self, text: &str) -> MobileResult<()> {
        let mut guard = self.state.lock().await;
        guard.progress_updates.push(text.to_owned());
        Ok(())
    }

    async fn send_file(&self, file_name: &str, mime_type: &str, data: &[u8]) -> MobileResult<()> {
        let mut guard = self.state.lock().await;
        guard.files.push(SimulatedFileMeta {
            file_name: file_name.to_owned(),
            mime_type: mime_type.to_owned(),
            size: data.len(),
        });
        Ok(())
    }
}

fn build_robot_view(cfg: MobileRobotConfig, status: MobileRobotStatus) -> MobileRobotView {
    let migration_code = encode_robot_migration_code(&cfg).unwrap_or_default();
    let short_code = short_migration_code(&migration_code);
    MobileRobotView {
        config: cfg,
        status,
        migration_code,
        short_code,
    }
}

fn validate_robot_credentials(cfg: &MobileRobotConfig) -> MobileResult<()> {
    match cfg.platform {
        MobilePlatformType::Feishu | MobilePlatformType::Lark => {
            let f = cfg.feishu.as_ref().ok_or_else(|| {
                MobileError::InvalidInput("Feishu/Lark requires feishu credentials".into())
            })?;
            if f.app_id.trim().is_empty() || f.app_secret.trim().is_empty() {
                return Err(MobileError::InvalidInput(
                    "Feishu appId and appSecret are required".into(),
                ));
            }
        }
        MobilePlatformType::Weixin => {
            let w = cfg.weixin.as_ref().ok_or_else(|| {
                MobileError::InvalidInput("Weixin requires weixin credentials".into())
            })?;
            if w.token.trim().is_empty() {
                return Err(MobileError::InvalidInput("Weixin token is required".into()));
            }
        }
        MobilePlatformType::Dingtalk => {
            let d = cfg.dingtalk.as_ref().ok_or_else(|| {
                MobileError::InvalidInput("DingTalk requires dingtalk credentials".into())
            })?;
            if d.client_id.trim().is_empty() || d.client_secret.trim().is_empty() {
                return Err(MobileError::InvalidInput(
                    "DingTalk clientId and clientSecret are required".into(),
                ));
            }
        }
        MobilePlatformType::Wecom => {
            let w = cfg.wecom.as_ref().ok_or_else(|| {
                MobileError::InvalidInput("WeCom requires wecom credentials".into())
            })?;
            if w.bot_id.trim().is_empty() || w.secret.trim().is_empty() {
                return Err(MobileError::InvalidInput(
                    "WeCom botId and secret are required".into(),
                ));
            }
        }
        MobilePlatformType::Qqbot => {
            let q = cfg.qqbot.as_ref().ok_or_else(|| {
                MobileError::InvalidInput("QQBot requires qqbot credentials".into())
            })?;
            if q.app_id.trim().is_empty() || q.app_secret.trim().is_empty() {
                return Err(MobileError::InvalidInput(
                    "QQBot appId and appSecret are required".into(),
                ));
            }
        }
    }
    Ok(())
}

fn is_user_admin(robot: &MobileRobotConfig, user_id: &str) -> bool {
    let uid = user_id.trim();
    if uid.is_empty() {
        return false;
    }
    if !robot.owner_id.trim().is_empty() && robot.owner_id.trim().eq_ignore_ascii_case(uid) {
        return true;
    }
    if let Some(admins) = &robot.admin_from {
        return admins
            .split(',')
            .map(str::trim)
            .any(|id| !id.is_empty() && id.eq_ignore_ascii_case(uid));
    }
    false
}

fn is_user_allowed(robot: &MobileRobotConfig, user_id: &str) -> bool {
    let uid = user_id.trim();
    if uid.is_empty() {
        return false;
    }
    if is_user_admin(robot, uid) {
        return true;
    }
    let allow = robot.allow_from.trim();
    if allow == "*" {
        return true;
    }
    if allow.is_empty() && robot.owner_id.trim().is_empty() {
        return true;
    }
    allow
        .split(',')
        .map(str::trim)
        .any(|id| !id.is_empty() && id.eq_ignore_ascii_case(uid))
}

fn user_role_label(robot: &MobileRobotConfig, user_id: &str) -> &'static str {
    if !robot.owner_id.trim().is_empty()
        && robot.owner_id.trim().eq_ignore_ascii_case(user_id.trim())
    {
        return "owner";
    }
    if is_user_admin(robot, user_id) {
        return "admin";
    }
    "user"
}

fn build_help_card(robot: &MobileRobotConfig) -> MobileCard {
    MobileCard::new(
        format!("Pigu 远程控制帮助 · {}", robot.name),
        concat!(
            "直接发送自然语言即可与 Pigu 对话，支持以下快捷指令（支持中文句号 `。`）：\n\n",
            "- `.status` — 查看当前项目、会话与连接状态\n",
            "- `.project list | switch <编号或路径>` — 查看/切换工作目录\n",
            "- `.chat list | new | switch <id> | history | compact | delete` — 会话管理\n",
            "- `.model list | switch <provider/model> | effort <档位>` — 切换模型\n",
            "- `.sh <命令>` — 在当前项目目录直接执行 Shell 命令\n",
            "- `.steer <指令>` / `.stop` / `.skip` — 运行中插话、中断或清空队列\n",
            "- `.send <文件路径>` — 回传工作区文件\n",
            "- `.access list | add <id> | remove <id> | whoami` — 访问白名单管理",
        ),
    )
}

fn extract_latest_assistant_reply(messages: &[SessionMessage]) -> String {
    for msg in messages {
        if let SessionMessage::Assistant { content, error, .. } = msg {
            let mut parts = Vec::new();
            for item in content {
                if let AssistantContent::Text { text, .. } = item
                    && !text.trim().is_empty()
                {
                    parts.push(text.trim().to_owned());
                }
            }
            if !parts.is_empty() {
                return parts.join("\n");
            }
            if let Some(err) = error {
                return format!("执行出错：{err:?}");
            }
        }
    }
    "(无输出)".to_owned()
}

fn truncate_preview(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push_str("...");
    }
    out
}

fn store_path(data_dir: &Path) -> PathBuf {
    data_dir.join("pigu-mobile-robots.json")
}

fn load_store(
    data_dir: &Path,
    legacy_data_dir: Option<&Path>,
    legacy_config_dir: Option<&Path>,
) -> PersistedMobileStore {
    let primary = store_path(data_dir);
    if let Ok(raw) = std::fs::read_to_string(&primary)
        && let Ok(parsed) = serde_json::from_str::<PersistedMobileStore>(&raw)
    {
        return parsed.normalize();
    }
    // Read-only fallback from legacy config/data dirs if present (never mutates legacy files).
    for dir in [legacy_config_dir, legacy_data_dir].into_iter().flatten() {
        for name in ["pigu-mobile-robots.json", "mobile-robots.json"] {
            let candidate = dir.join(name);
            if let Ok(raw) = std::fs::read_to_string(&candidate)
                && let Ok(parsed) = serde_json::from_str::<PersistedMobileStore>(&raw)
            {
                return parsed.normalize();
            }
        }
    }
    PersistedMobileStore::default()
}

fn persist_store(data_dir: &Path, store: &PersistedMobileStore) -> MobileResult<()> {
    std::fs::create_dir_all(data_dir)?;
    let path = store_path(data_dir);
    let tmp = path.with_extension(format!("json.tmp.{}", Uuid::new_v4().simple()));
    let json = serde_json::to_string_pretty(store)
        .map_err(|e| MobileError::InvalidInput(format!("failed serializing mobile store: {e}")))?;
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

fn now_ms() -> i64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    i64::try_from(millis).unwrap_or(i64::MAX)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use pigu_core::SessionEngineConfig;
    use pigu_db::{OpenOptions, PiguDb};
    use pigu_providers::{
        ChatMessage, ChatRequest, LlmProvider, ProviderRegistry, ProviderResult, StreamChunk,
        UserContentPart,
    };
    use pigu_schema::mobile::{FeishuCredentials, RemoteServerEntry};
    use pigu_schema::provider::{
        ModelCapabilities, ModelCost, ModelInfo, ModelLimit, ProviderInfo, ProviderProtocol,
    };
    use pigu_tools::McpManager;
    use tempfile::TempDir;
    use tokio::sync::mpsc;

    use super::*;

    struct EchoProvider;

    #[async_trait]
    impl LlmProvider for EchoProvider {
        async fn stream(
            &self,
            request: ChatRequest,
            tx: mpsc::Sender<ProviderResult<StreamChunk>>,
            _cancel: CancellationToken,
        ) -> ProviderResult<()> {
            let last = request
                .messages
                .iter()
                .rev()
                .find_map(|m| match m {
                    ChatMessage::User(parts) => parts.iter().find_map(|p| match p {
                        UserContentPart::Text(t) => Some(t.clone()),
                        UserContentPart::ImageBase64 { .. } => None,
                    }),
                    _ => None,
                })
                .unwrap_or_default();
            let _ = tx
                .send(Ok(StreamChunk::TextDelta(format!(
                    "PiguMobileEcho: {last}"
                ))))
                .await;
            let _ = tx
                .send(Ok(StreamChunk::Finish {
                    reason: "stop".into(),
                }))
                .await;
            Ok(())
        }
    }

    #[tokio::test]
    async fn exercises_robot_crud_acl_migration_commands_and_prompt_simulation() {
        let dir = TempDir::new().unwrap();
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();
        let providers = ProviderRegistry::empty();
        let mut models = BTreeMap::new();
        models.insert(
            "echo-1".into(),
            ModelInfo {
                id: "echo-1".into(),
                provider_id: "mock".into(),
                name: "Echo 1".into(),
                protocol: Some(ProviderProtocol::OpenAiChat),
                model_type: "chat".into(),
                limit: ModelLimit::default(),
                cost: ModelCost::default(),
                capabilities: ModelCapabilities::default(),
                variants: Vec::new(),
                status: "active".into(),
            },
        );
        providers.register_override(
            ProviderInfo {
                id: "mock".into(),
                name: "Mock".into(),
                source: "custom".into(),
                env: Vec::new(),
                base_url: None,
                available: true,
                binary_path: None,
                models,
            },
            Arc::new(EchoProvider),
        );

        let engine = SessionEngine::new(
            SessionEngineConfig {
                default_directory: dir.path().to_path_buf(),
                home_dir: dir.path().join("home"),
                config_dir: dir.path().join("config"),
                memory_data_dir: dir.path().join("data"),
                auto_approve_permissions: true,
            },
            db,
            providers,
            McpManager::new(),
        );
        let remotes = RemoteServerRegistry::new();
        let mgr = MobileManager::new(
            MobileManagerConfig {
                data_dir: dir.path().join("data"),
                legacy_data_dir: None,
                legacy_config_dir: None,
                default_directory: dir.path().to_path_buf(),
                auto_connect: false,
            },
            engine,
            remotes.clone(),
        );

        // 1. Create robot & check migration code import round-trip
        let created = mgr
            .create_robot(CreateRobotPayload {
                name: "Test Feishu".into(),
                platform: MobilePlatformType::Feishu,
                enabled: Some(true),
                owner_id: Some("ou_owner".into()),
                allow_from: Some("ou_owner".into()),
                admin_from: None,
                feishu: Some(FeishuCredentials {
                    app_id: "cli_test".into(),
                    app_secret: "sec_test".into(),
                    domain: None,
                }),
                weixin: None,
                dingtalk: None,
                wecom: None,
                qqbot: None,
            })
            .await
            .unwrap();
        assert!(created.migration_code.starts_with("AL-ROBOT-1."));

        let imported = mgr
            .import_robot(&ImportRobotPayload {
                code: created.migration_code.clone(),
            })
            .await
            .unwrap();
        assert_eq!(imported.config.platform, MobilePlatformType::Feishu);
        assert_eq!(mgr.list_robots().await.len(), 2);

        // 2. Sync remotes shared with pigu-swarm
        mgr.sync_remotes(RemoteServerSyncPayload {
            remotes: vec![RemoteServerEntry {
                key: "gpu-1".into(),
                name: "GPU Box".into(),
                url: "http://127.0.0.1:50158".into(),
                password: None,
            }],
        });
        assert_eq!(remotes.list().len(), 1);

        // 3. Unauthorized user rejected cleanly
        let denied = mgr
            .simulate_inbound(SimulateInboundPayload {
                robot_id: created.config.id.clone(),
                user_id: "ou_stranger".into(),
                user_name: None,
                chat_id: Some("chat_1".into()),
                text: ".status".into(),
                audio_base64: None,
                audio_mime_type: None,
                audio_file_name: None,
                file_base64: None,
                file_mime_type: None,
                file_name: None,
            })
            .await
            .unwrap();
        assert!(denied.card_titles[0].contains("未授权"));

        // 4. Owner runs full-width Chinese `.help` and `.access add ou_stranger`
        let help = mgr
            .simulate_inbound(SimulateInboundPayload {
                robot_id: created.config.id.clone(),
                user_id: "ou_owner".into(),
                user_name: Some("Alice".into()),
                chat_id: Some("chat_1".into()),
                text: "。help".into(),
                audio_base64: None,
                audio_mime_type: None,
                audio_file_name: None,
                file_base64: None,
                file_mime_type: None,
                file_name: None,
            })
            .await
            .unwrap();
        assert!(help.card_markdowns[0].contains(".project"));

        let acl = mgr
            .simulate_inbound(SimulateInboundPayload {
                robot_id: created.config.id.clone(),
                user_id: "ou_owner".into(),
                user_name: None,
                chat_id: Some("chat_1".into()),
                text: ".access add ou_stranger".into(),
                audio_base64: None,
                audio_mime_type: None,
                audio_file_name: None,
                file_base64: None,
                file_mime_type: None,
                file_name: None,
            })
            .await
            .unwrap();
        assert!(acl.texts[0].contains("ou_stranger"));

        // 5. Newly allowed user sends a real prompt routed to EchoProvider
        let replied = mgr
            .simulate_inbound(SimulateInboundPayload {
                robot_id: created.config.id.clone(),
                user_id: "ou_stranger".into(),
                user_name: None,
                chat_id: Some("chat_1".into()),
                text: "hello mobile pigu".into(),
                audio_base64: None,
                audio_mime_type: None,
                audio_file_name: None,
                file_base64: None,
                file_mime_type: None,
                file_name: None,
            })
            .await
            .unwrap();
        assert!(replied.card_markdowns[0].contains("PiguMobileEcho: hello mobile pigu"));

        // 6. Clean delete & shutdown
        mgr.delete_robot(&imported.config.id).await.unwrap();
        assert_eq!(mgr.list_robots().await.len(), 1);
        mgr.shutdown_all().await;
    }
}
