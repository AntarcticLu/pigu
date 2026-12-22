//! Mobile 5-platform remote IM bot configuration, QR setup, migration code, and simulation schemas.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Supported mobile IM platforms (`feishu`, `lark`, `weixin`, `dingtalk`, `wecom`, `qqbot`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MobilePlatformType {
    /// Feishu (China).
    Feishu,
    /// Lark (International Feishu).
    Lark,
    /// Weixin iLink bot.
    Weixin,
    /// `DingTalk` Stream bot.
    Dingtalk,
    /// `WeCom` AI WebSocket bot.
    Wecom,
    /// QQ Official Bot.
    Qqbot,
}

impl MobilePlatformType {
    /// Canonical lowercase wire slug.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Feishu => "feishu",
            Self::Lark => "lark",
            Self::Weixin => "weixin",
            Self::Dingtalk => "dingtalk",
            Self::Wecom => "wecom",
            Self::Qqbot => "qqbot",
        }
    }

    /// Parses platform aliases (`wechat`, `ilink`, `wework`, `qq`, etc.).
    #[must_use]
    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "feishu" => Some(Self::Feishu),
            "lark" => Some(Self::Lark),
            "weixin" | "wechat" | "ilink" => Some(Self::Weixin),
            "dingtalk" => Some(Self::Dingtalk),
            "wecom" | "wework" => Some(Self::Wecom),
            "qqbot" | "qq" => Some(Self::Qqbot),
            _ => None,
        }
    }
}

/// Feishu / Lark app credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuCredentials {
    /// Feishu App ID (`cli_...`).
    #[serde(rename = "appId")]
    pub app_id: String,
    /// Feishu App Secret.
    #[serde(rename = "appSecret")]
    pub app_secret: String,
    /// Optional `OpenAPI` base URL override (defaults to `https://open.feishu.cn` or Lark).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
}

/// Weixin iLink bot credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeixinCredentials {
    /// iLink bot bearer token.
    pub token: String,
    /// Optional iLink base URL override.
    #[serde(rename = "baseUrl", skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Optional iLink account/bot ID.
    #[serde(rename = "accountId", skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}

/// `DingTalk` Stream credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DingTalkCredentials {
    /// `DingTalk` Client ID / App Key.
    #[serde(rename = "clientId")]
    pub client_id: String,
    /// `DingTalk` Client Secret / App Secret.
    #[serde(rename = "clientSecret")]
    pub client_secret: String,
}

/// `WeCom` AI WebSocket credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeComCredentials {
    /// `WeCom` AI Bot ID.
    #[serde(rename = "botId")]
    pub bot_id: String,
    /// `WeCom` AI Bot Secret.
    pub secret: String,
}

/// QQ Official Bot credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QQBotCredentials {
    /// QQ Bot App ID.
    #[serde(rename = "appId")]
    pub app_id: String,
    /// QQ Bot App Secret.
    #[serde(rename = "appSecret")]
    pub app_secret: String,
    /// Whether to target QQ sandbox API (`sandbox.api.sgroup.qq.com`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<bool>,
}

/// Runtime connection state of a mobile bot connector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MobileConnectionState {
    /// Active and receiving messages.
    Connected,
    /// Handshaking or reconnecting.
    Connecting,
    /// Disconnected due to error.
    Error,
    /// Intentionally stopped/disabled.
    Stopped,
}

/// Live status block on [`MobileRobotView`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MobileRobotStatus {
    /// Connection state.
    pub state: MobileConnectionState,
    /// Optional last error detail.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Persisted mobile robot configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MobileRobotConfig {
    /// Unique robot ID (`bot_...`).
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Target IM platform.
    pub platform: MobilePlatformType,
    /// Whether connector starts automatically.
    pub enabled: bool,
    /// Primary owner user ID (always allowed & admin).
    #[serde(rename = "ownerID")]
    pub owner_id: String,
    /// Comma-separated allowed user IDs or `"*"`.
    #[serde(rename = "allowFrom")]
    pub allow_from: String,
    /// Optional comma-separated admin user IDs.
    #[serde(rename = "adminFrom", skip_serializing_if = "Option::is_none")]
    pub admin_from: Option<String>,
    /// Cached display names keyed by user ID.
    #[serde(rename = "userNames", skip_serializing_if = "Option::is_none")]
    pub user_names: Option<BTreeMap<String, String>>,
    /// Feishu / Lark credentials.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feishu: Option<FeishuCredentials>,
    /// Weixin credentials.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weixin: Option<WeixinCredentials>,
    /// `DingTalk` credentials.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dingtalk: Option<DingTalkCredentials>,
    /// `WeCom` credentials.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wecom: Option<WeComCredentials>,
    /// `QQBot` credentials.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qqbot: Option<QQBotCredentials>,
    /// Creation timestamp (Unix ms).
    #[serde(rename = "createdAt")]
    pub created_at: i64,
    /// Last update timestamp (Unix ms).
    #[serde(rename = "updatedAt")]
    pub updated_at: i64,
}

/// Public API view returned by `GET/POST/PATCH /api/experimental/mobile/robots`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MobileRobotView {
    /// Embedded persisted robot config fields.
    #[serde(flatten)]
    pub config: MobileRobotConfig,
    /// Live connector status.
    pub status: MobileRobotStatus,
    /// Portable `AL-ROBOT-1.<b64>.<sha256>` migration code.
    #[serde(rename = "migrationCode")]
    pub migration_code: String,
    /// Truncated preview of `migration_code`.
    #[serde(rename = "shortCode")]
    pub short_code: String,
}

/// Request body for `POST /api/experimental/mobile/robots`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRobotPayload {
    /// Display name.
    pub name: String,
    /// IM platform.
    pub platform: MobilePlatformType,
    /// Optional initial enabled flag (defaults to `true`).
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Optional owner user ID.
    #[serde(rename = "ownerID", default)]
    pub owner_id: Option<String>,
    /// Optional comma-separated allowed user IDs.
    #[serde(rename = "allowFrom", default)]
    pub allow_from: Option<String>,
    /// Optional comma-separated admin user IDs.
    #[serde(rename = "adminFrom", default)]
    pub admin_from: Option<String>,
    /// Feishu credentials.
    #[serde(default)]
    pub feishu: Option<FeishuCredentials>,
    /// Weixin credentials.
    #[serde(default)]
    pub weixin: Option<WeixinCredentials>,
    /// `DingTalk` credentials.
    #[serde(default)]
    pub dingtalk: Option<DingTalkCredentials>,
    /// `WeCom` credentials.
    #[serde(default)]
    pub wecom: Option<WeComCredentials>,
    /// `QQBot` credentials.
    #[serde(default)]
    pub qqbot: Option<QQBotCredentials>,
}

/// Request body for `PATCH /api/experimental/mobile/robots/{robotID}`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateRobotPayload {
    /// Updated display name.
    #[serde(default)]
    pub name: Option<String>,
    /// Updated enabled flag.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Updated owner user ID.
    #[serde(rename = "ownerID", default)]
    pub owner_id: Option<String>,
    /// Updated allow-from list.
    #[serde(rename = "allowFrom", default)]
    pub allow_from: Option<String>,
    /// Updated admin-from list.
    #[serde(rename = "adminFrom", default)]
    pub admin_from: Option<String>,
    /// Updated Feishu credentials.
    #[serde(default)]
    pub feishu: Option<FeishuCredentials>,
    /// Updated Weixin credentials.
    #[serde(default)]
    pub weixin: Option<WeixinCredentials>,
    /// Updated `DingTalk` credentials.
    #[serde(default)]
    pub dingtalk: Option<DingTalkCredentials>,
    /// Updated `WeCom` credentials.
    #[serde(default)]
    pub wecom: Option<WeComCredentials>,
    /// Updated `QQBot` credentials.
    #[serde(default)]
    pub qqbot: Option<QQBotCredentials>,
}

/// Request body for `POST /api/experimental/mobile/import`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportRobotPayload {
    /// `AL-ROBOT-1...` or `AL-FEISHU-1...` migration code string.
    pub code: String,
}

/// Response for `POST /api/experimental/mobile/qr/feishu/begin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuQrBeginResponse {
    /// Device authorization code to poll with.
    #[serde(rename = "deviceCode")]
    pub device_code: String,
    /// Prepared registration URL encoded into QR code.
    #[serde(rename = "qrUrl")]
    pub qr_url: String,
    /// Raw verification URL.
    #[serde(rename = "verificationUrl")]
    pub verification_url: String,
    /// Recommended poll interval in seconds.
    pub interval: u64,
    /// Expiry duration in seconds.
    #[serde(rename = "expireIn")]
    pub expire_in: u64,
    /// Accounts base URL (`accounts.feishu.cn` or `accounts.larksuite.com`).
    #[serde(rename = "baseUrl")]
    pub base_url: String,
}

/// Request body for `POST /api/experimental/mobile/qr/feishu/poll`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeishuQrPollPayload {
    /// Device code returned by `feishu/begin`.
    #[serde(rename = "deviceCode")]
    pub device_code: String,
    /// Optional base URL override.
    #[serde(rename = "baseUrl", default)]
    pub base_url: Option<String>,
}

/// Response for `POST /api/experimental/mobile/qr/feishu/poll`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuQrPollResponse {
    /// `"pending"`, `"completed"`, `"expired"`, or `"denied"`.
    pub status: String,
    /// Active accounts base URL.
    #[serde(rename = "baseUrl")]
    pub base_url: String,
    /// Created Feishu App ID when `completed`.
    #[serde(rename = "appId", skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    /// Created Feishu App Secret when `completed`.
    #[serde(rename = "appSecret", skip_serializing_if = "Option::is_none")]
    pub app_secret: Option<String>,
    /// Scanned owner's Open ID.
    #[serde(rename = "ownerOpenId", skip_serializing_if = "Option::is_none")]
    pub owner_open_id: Option<String>,
    /// Discovered bot display name.
    #[serde(rename = "botName", skip_serializing_if = "Option::is_none")]
    pub bot_name: Option<String>,
    /// Lark `OpenAPI` base URL override if international tenant.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// Optional error message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Response for `POST /api/experimental/mobile/qr/weixin/begin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeixinQrBeginResponse {
    /// QR polling key.
    #[serde(rename = "qrcodeKey")]
    pub qrcode_key: String,
    /// URL/content to encode in QR code.
    #[serde(rename = "qrUrl")]
    pub qr_url: String,
}

/// Request body for `POST /api/experimental/mobile/qr/weixin/poll`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeixinQrPollPayload {
    /// QR key returned by `weixin/begin`.
    #[serde(rename = "qrcodeKey")]
    pub qrcode_key: String,
}

/// Response for `POST /api/experimental/mobile/qr/weixin/poll`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeixinQrPollResponse {
    /// `"waiting"`, `"scanned"`, `"completed"`, or `"expired"`.
    pub status: String,
    /// Bot token once confirmed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// Bot account ID once confirmed.
    #[serde(rename = "botId", skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<String>,
    /// Resolved iLink base URL.
    #[serde(rename = "baseUrl", skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Scanned user ID.
    #[serde(rename = "userId", skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
}

/// One connected SSH remote server endpoint synced from Pigu Desktop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteServerEntry {
    /// Unique server key.
    pub key: String,
    /// Human-readable display name.
    pub name: String,
    /// Local loopback tunnel origin (e.g. `http://127.0.0.1:50158`).
    pub url: String,
    /// Optional HTTP Basic Auth password.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

/// Request body for `POST /api/experimental/mobile/remotes`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RemoteServerSyncPayload {
    /// Complete active list of connected SSH remote servers.
    pub remotes: Vec<RemoteServerEntry>,
}

/// Request body for `POST /api/experimental/mobile/transcribe`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MobileTranscribePayload {
    /// Base64-encoded audio bytes.
    #[serde(rename = "audioBase64")]
    pub audio_base64: String,
    /// MIME type (`audio/wav`, `audio/webm`, `audio/ogg`, etc.).
    #[serde(rename = "mimeType")]
    pub mime_type: String,
    /// Optional filename.
    #[serde(rename = "fileName", default)]
    pub file_name: Option<String>,
}

/// Response body for `POST /api/experimental/mobile/transcribe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MobileTranscribeResponse {
    /// Transcribed text.
    pub text: String,
}

/// Request body for `POST /api/experimental/mobile/simulate`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimulateInboundPayload {
    /// Target robot ID.
    #[serde(rename = "robotId")]
    pub robot_id: String,
    /// Simulated sender user ID.
    #[serde(rename = "userId")]
    pub user_id: String,
    /// Optional sender display name.
    #[serde(rename = "userName", default)]
    pub user_name: Option<String>,
    /// Optional chat/group ID.
    #[serde(rename = "chatId", default)]
    pub chat_id: Option<String>,
    /// Text message or dot-command.
    pub text: String,
    /// Optional base64 audio attachment.
    #[serde(rename = "audioBase64", default)]
    pub audio_base64: Option<String>,
    /// Optional audio MIME type.
    #[serde(rename = "audioMimeType", default)]
    pub audio_mime_type: Option<String>,
    /// Optional audio filename.
    #[serde(rename = "audioFileName", default)]
    pub audio_file_name: Option<String>,
    /// Optional base64 file attachment.
    #[serde(rename = "fileBase64", default)]
    pub file_base64: Option<String>,
    /// Optional file MIME type.
    #[serde(rename = "fileMimeType", default)]
    pub file_mime_type: Option<String>,
    /// Optional filename.
    #[serde(rename = "fileName", default)]
    pub file_name: Option<String>,
}

/// Captured file attachment returned by [`SimulateInboundResponse`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimulatedFileMeta {
    /// Filename.
    #[serde(rename = "fileName")]
    pub file_name: String,
    /// MIME type.
    #[serde(rename = "mimeType")]
    pub mime_type: String,
    /// Payload size in bytes.
    pub size: usize,
}

/// Response body for `POST /api/experimental/mobile/simulate`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimulateInboundResponse {
    /// Titles of emitted interactive cards.
    #[serde(rename = "cardTitles")]
    pub card_titles: Vec<String>,
    /// Rendered markdown fallbacks of emitted cards.
    #[serde(rename = "cardMarkdowns")]
    pub card_markdowns: Vec<String>,
    /// Plain text replies emitted.
    pub texts: Vec<String>,
    /// Files sent back to the user.
    pub files: Vec<SimulatedFileMeta>,
    /// Intermediate progress updates captured.
    #[serde(rename = "progressUpdates")]
    pub progress_updates: Vec<String>,
}

/// Global mobile remote-work settings (`GET/PATCH /api/experimental/mobile/settings`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MobileSettings {
    /// Whether sleep prevention is requested when mobile bots are running.
    #[serde(rename = "preventSleep")]
    pub prevent_sleep: bool,
    /// Whether sleep prevention is currently active.
    pub active: bool,
}

/// Patch payload for `PATCH /api/experimental/mobile/settings`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateMobileSettingsPayload {
    /// Updated sleep-prevention toggle.
    #[serde(rename = "preventSleep", default)]
    pub prevent_sleep: Option<bool>,
}
