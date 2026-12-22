//! Portable `AL-ROBOT-1` and legacy `AL-FEISHU-1` robot migration code encoding/decoding.

use std::collections::HashSet;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use pigu_schema::mobile::{
    DingTalkCredentials, FeishuCredentials, MobilePlatformType, MobileRobotConfig,
    QQBotCredentials, WeComCredentials, WeixinCredentials,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{MobileError, MobileResult};

/// Canonical universal robot migration code prefix.
pub const UNIVERSAL_ROBOT_MIGRATION_PREFIX: &str = "AL-ROBOT-1";
/// Legacy Feishu-only migration code prefix (read-compatible).
pub const FEISHU_MIGRATION_PREFIX: &str = "AL-FEISHU-1";

/// Feishu credential block inside a portable migration payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuMigrationCredentials {
    /// Feishu App ID.
    pub app_id: String,
    /// Feishu App Secret.
    pub app_secret: String,
    /// Optional domain override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
}

/// Weixin `iLink` credential block inside a portable migration payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeixinMigrationCredentials {
    /// Bot bearer token.
    pub token: String,
    /// Optional `iLink` base URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Optional account/bot ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}

/// `DingTalk` credential block inside a portable migration payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DingTalkMigrationCredentials {
    /// Client ID.
    pub client_id: String,
    /// Client Secret.
    pub client_secret: String,
}

/// `WeCom` credential block inside a portable migration payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeComMigrationCredentials {
    /// Transport mode (`websocket`).
    pub mode: String,
    /// Bot ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<String>,
    /// Bot secret.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bot_secret: Option<String>,
    /// Legacy secret alias.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
}

/// `QQBot` credential block inside a portable migration payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QQBotMigrationCredentials {
    /// QQ Bot App ID.
    pub app_id: String,
    /// QQ Bot App Secret.
    pub app_secret: String,
    /// Optional sandbox flag.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<bool>,
}

/// Portable JSON payload serialized inside `AL-ROBOT-1.<b64url>.<sha256_8>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UniversalRobotMigrationPayload {
    /// Payload schema version (`1`).
    pub v: u32,
    /// Kind tag (`"universal_robot"`).
    pub kind: String,
    /// Target IM platform.
    pub platform: MobilePlatformType,
    /// Optional display name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional working directory hint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_dir: Option<String>,
    /// Optional primary owner ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<String>,
    /// Optional comma-separated allow list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_from: Option<String>,
    /// Optional comma-separated admin list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub admin_from: Option<String>,
    /// Feishu credentials.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feishu: Option<FeishuMigrationCredentials>,
    /// Weixin credentials.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weixin: Option<WeixinMigrationCredentials>,
    /// `DingTalk` credentials.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dingtalk: Option<DingTalkMigrationCredentials>,
    /// `WeCom` credentials.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wecom: Option<WeComMigrationCredentials>,
    /// `QQBot` credentials.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qqbot: Option<QQBotMigrationCredentials>,
}

/// Normalizes `allowFrom` by preserving `"*"` or deduplicating while ensuring `owner_id` is included first.
#[must_use]
pub fn normalize_allow_from_with_owner(owner_id: &str, allow_from: &str) -> String {
    let owner = owner_id.trim();
    let raw = allow_from.trim();
    if raw == "*" {
        return "*".to_owned();
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut push_id = |id: &str| {
        let clean = id.trim();
        if clean.is_empty() || clean == "*" {
            return;
        }
        let lower = clean.to_ascii_lowercase();
        if seen.insert(lower) {
            out.push(clean.to_owned());
        }
    };
    if !owner.is_empty() {
        push_id(owner);
    }
    for part in raw.split(',') {
        push_id(part);
    }
    out.join(",")
}

/// Builds a [`UniversalRobotMigrationPayload`] from a [`MobileRobotConfig`].
pub fn build_migration_payload(
    robot: &MobileRobotConfig,
) -> MobileResult<UniversalRobotMigrationPayload> {
    let owner = robot.owner_id.trim();
    let allow_from = normalize_allow_from_with_owner(owner, &robot.allow_from);
    let mut payload = UniversalRobotMigrationPayload {
        v: 1,
        kind: "universal_robot".to_owned(),
        platform: robot.platform,
        name: (!robot.name.trim().is_empty()).then(|| robot.name.trim().to_owned()),
        work_dir: None,
        owner_id: (!owner.is_empty()).then(|| owner.to_owned()),
        allow_from: (!allow_from.is_empty()).then_some(allow_from),
        admin_from: robot
            .admin_from
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        feishu: None,
        weixin: None,
        dingtalk: None,
        wecom: None,
        qqbot: None,
    };

    match robot.platform {
        MobilePlatformType::Feishu | MobilePlatformType::Lark => {
            let creds = robot.feishu.as_ref().ok_or_else(|| {
                MobileError::InvalidInput("Feishu migration requires appId and appSecret".into())
            })?;
            let app_id = creds.app_id.trim();
            let app_secret = creds.app_secret.trim();
            if app_id.is_empty() || app_secret.is_empty() {
                return Err(MobileError::InvalidInput(
                    "Feishu migration requires appId and appSecret".into(),
                ));
            }
            payload.feishu = Some(FeishuMigrationCredentials {
                app_id: app_id.to_owned(),
                app_secret: app_secret.to_owned(),
                domain: creds
                    .domain
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            });
        }
        MobilePlatformType::Weixin => {
            let creds = robot.weixin.as_ref().ok_or_else(|| {
                MobileError::InvalidInput("Weixin migration requires token".into())
            })?;
            let token = creds.token.trim();
            if token.is_empty() {
                return Err(MobileError::InvalidInput(
                    "Weixin migration requires token".into(),
                ));
            }
            payload.weixin = Some(WeixinMigrationCredentials {
                token: token.to_owned(),
                base_url: creds
                    .base_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                account_id: creds
                    .account_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            });
        }
        MobilePlatformType::Dingtalk => {
            let creds = robot.dingtalk.as_ref().ok_or_else(|| {
                MobileError::InvalidInput(
                    "DingTalk migration requires clientId and clientSecret".into(),
                )
            })?;
            let client_id = creds.client_id.trim();
            let client_secret = creds.client_secret.trim();
            if client_id.is_empty() || client_secret.is_empty() {
                return Err(MobileError::InvalidInput(
                    "DingTalk migration requires clientId and clientSecret".into(),
                ));
            }
            payload.dingtalk = Some(DingTalkMigrationCredentials {
                client_id: client_id.to_owned(),
                client_secret: client_secret.to_owned(),
            });
        }
        MobilePlatformType::Wecom => {
            let creds = robot.wecom.as_ref().ok_or_else(|| {
                MobileError::InvalidInput("WeCom migration requires botId and secret".into())
            })?;
            let bot_id = creds.bot_id.trim();
            let secret = creds.secret.trim();
            if bot_id.is_empty() || secret.is_empty() {
                return Err(MobileError::InvalidInput(
                    "WeCom migration requires botId and secret".into(),
                ));
            }
            payload.wecom = Some(WeComMigrationCredentials {
                mode: "websocket".to_owned(),
                bot_id: Some(bot_id.to_owned()),
                bot_secret: Some(secret.to_owned()),
                secret: None,
            });
        }
        MobilePlatformType::Qqbot => {
            let creds = robot.qqbot.as_ref().ok_or_else(|| {
                MobileError::InvalidInput("QQBot migration requires appId and appSecret".into())
            })?;
            let app_id = creds.app_id.trim();
            let app_secret = creds.app_secret.trim();
            if app_id.is_empty() || app_secret.is_empty() {
                return Err(MobileError::InvalidInput(
                    "QQBot migration requires appId and appSecret".into(),
                ));
            }
            payload.qqbot = Some(QQBotMigrationCredentials {
                app_id: app_id.to_owned(),
                app_secret: app_secret.to_owned(),
                sandbox: creds.sandbox.filter(|v| *v),
            });
        }
    }

    Ok(payload)
}

/// Encodes a [`UniversalRobotMigrationPayload`] into `AL-ROBOT-1.<b64url>.<sha256_8>`.
pub fn encode_migration_payload(payload: &UniversalRobotMigrationPayload) -> MobileResult<String> {
    let json = serde_json::to_string(payload).map_err(|e| {
        MobileError::InvalidInput(format!("failed to serialize migration payload: {e}"))
    })?;
    let b64 = URL_SAFE_NO_PAD.encode(json.as_bytes());
    let sum = compute_checksum(UNIVERSAL_ROBOT_MIGRATION_PREFIX, &b64);
    Ok(format!("{UNIVERSAL_ROBOT_MIGRATION_PREFIX}.{b64}.{sum}"))
}

/// Encodes a [`MobileRobotConfig`] into its portable `AL-ROBOT-1...` string.
pub fn encode_robot_migration_code(robot: &MobileRobotConfig) -> MobileResult<String> {
    let payload = build_migration_payload(robot)?;
    encode_migration_payload(&payload)
}

/// Returns a human-friendly abbreviated preview of a migration code.
#[must_use]
pub fn short_migration_code(code: &str) -> String {
    let trimmed = code.trim();
    if trimmed.len() <= 28 {
        return trimmed.to_owned();
    }
    let head: String = trimmed.chars().take(16).collect();
    let tail_chars: Vec<char> = trimmed.chars().rev().take(10).collect();
    let tail: String = tail_chars.into_iter().rev().collect();
    format!("{head}...{tail}")
}

/// Decodes either `AL-ROBOT-1.<b64>.<sum>` or legacy `AL-FEISHU-1.<b64>.<sum>`.
pub fn decode_migration_code(raw: &str) -> MobileResult<UniversalRobotMigrationPayload> {
    let cleaned: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    if cleaned.is_empty() {
        return Err(MobileError::InvalidInput("Migration code is empty".into()));
    }

    if cleaned.starts_with(&format!("{FEISHU_MIGRATION_PREFIX}.")) {
        return decode_legacy_feishu_code(&cleaned);
    }

    let parts: Vec<&str> = cleaned.split('.').collect();
    if parts.len() != 3 || parts[0] != UNIVERSAL_ROBOT_MIGRATION_PREFIX {
        return Err(MobileError::InvalidInput(format!(
            "Invalid migration code format (expected {UNIVERSAL_ROBOT_MIGRATION_PREFIX}.<payload>.<checksum>)"
        )));
    }
    let b64 = parts[1];
    let got_sum = parts[2].to_ascii_lowercase();
    let want_sum = compute_checksum(UNIVERSAL_ROBOT_MIGRATION_PREFIX, b64);
    if got_sum != want_sum {
        return Err(MobileError::InvalidInput(
            "Migration code checksum mismatch (string may be truncated or modified)".into(),
        ));
    }

    let raw_bytes = URL_SAFE_NO_PAD
        .decode(b64)
        .map_err(|e| MobileError::InvalidInput(format!("Invalid migration code base64: {e}")))?;
    let parsed: serde_json::Value = serde_json::from_slice(&raw_bytes)
        .map_err(|e| MobileError::InvalidInput(format!("Invalid migration code JSON: {e}")))?;

    let platform_raw = parsed
        .get("platform")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let platform = MobilePlatformType::parse_loose(platform_raw).ok_or_else(|| {
        MobileError::InvalidInput(format!("Unsupported robot platform: {platform_raw}"))
    })?;

    let owner_id = parsed
        .get("owner_id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let raw_allow = parsed
        .get("allow_from")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let allow_from = normalize_allow_from_with_owner(owner_id, raw_allow);

    Ok(UniversalRobotMigrationPayload {
        v: parsed
            .get("v")
            .and_then(serde_json::Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(1),
        kind: "universal_robot".to_owned(),
        platform,
        name: parsed
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        work_dir: parsed
            .get("work_dir")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        owner_id: (!owner_id.is_empty()).then(|| owner_id.to_owned()),
        allow_from: (!allow_from.is_empty()).then_some(allow_from),
        admin_from: parsed
            .get("admin_from")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        feishu: parsed
            .get("feishu")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok()),
        weixin: parsed
            .get("weixin")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok()),
        dingtalk: parsed
            .get("dingtalk")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok()),
        wecom: parsed
            .get("wecom")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok()),
        qqbot: parsed
            .get("qqbot")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok()),
    })
}

/// Converts a decoded [`UniversalRobotMigrationPayload`] into typed platform credential options.
pub fn payload_to_robot_config(
    payload: &UniversalRobotMigrationPayload,
    id: String,
    now_ms: i64,
) -> MobileResult<MobileRobotConfig> {
    let owner_id = payload.owner_id.clone().unwrap_or_default();
    let allow_from =
        normalize_allow_from_with_owner(&owner_id, payload.allow_from.as_deref().unwrap_or(""));
    let name = payload
        .name
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("Pigu {} Bot", payload.platform.as_str()));

    let mut cfg = MobileRobotConfig {
        id,
        name,
        platform: payload.platform,
        enabled: true,
        owner_id,
        allow_from,
        admin_from: payload.admin_from.clone(),
        user_names: None,
        feishu: None,
        weixin: None,
        dingtalk: None,
        wecom: None,
        qqbot: None,
        created_at: now_ms,
        updated_at: now_ms,
    };

    match payload.platform {
        MobilePlatformType::Feishu | MobilePlatformType::Lark => {
            let f = payload.feishu.as_ref().ok_or_else(|| {
                MobileError::InvalidInput("Migration payload missing feishu credentials".into())
            })?;
            cfg.feishu = Some(FeishuCredentials {
                app_id: f.app_id.trim().to_owned(),
                app_secret: f.app_secret.trim().to_owned(),
                domain: f.domain.clone(),
            });
        }
        MobilePlatformType::Weixin => {
            let w = payload.weixin.as_ref().ok_or_else(|| {
                MobileError::InvalidInput("Migration payload missing weixin credentials".into())
            })?;
            cfg.weixin = Some(WeixinCredentials {
                token: w.token.trim().to_owned(),
                base_url: w.base_url.clone(),
                account_id: w.account_id.clone(),
            });
        }
        MobilePlatformType::Dingtalk => {
            let d = payload.dingtalk.as_ref().ok_or_else(|| {
                MobileError::InvalidInput("Migration payload missing dingtalk credentials".into())
            })?;
            cfg.dingtalk = Some(DingTalkCredentials {
                client_id: d.client_id.trim().to_owned(),
                client_secret: d.client_secret.trim().to_owned(),
            });
        }
        MobilePlatformType::Wecom => {
            let w = payload.wecom.as_ref().ok_or_else(|| {
                MobileError::InvalidInput("Migration payload missing wecom credentials".into())
            })?;
            let bot_id = w.bot_id.as_deref().unwrap_or_default().trim();
            let secret = w
                .bot_secret
                .as_deref()
                .or(w.secret.as_deref())
                .unwrap_or_default()
                .trim();
            if bot_id.is_empty() || secret.is_empty() {
                return Err(MobileError::InvalidInput(
                    "WeCom migration payload missing bot_id or bot_secret".into(),
                ));
            }
            cfg.wecom = Some(WeComCredentials {
                bot_id: bot_id.to_owned(),
                secret: secret.to_owned(),
            });
        }
        MobilePlatformType::Qqbot => {
            let q = payload.qqbot.as_ref().ok_or_else(|| {
                MobileError::InvalidInput("Migration payload missing qqbot credentials".into())
            })?;
            cfg.qqbot = Some(QQBotCredentials {
                app_id: q.app_id.trim().to_owned(),
                app_secret: q.app_secret.trim().to_owned(),
                sandbox: q.sandbox,
            });
        }
    }

    Ok(cfg)
}

fn decode_legacy_feishu_code(cleaned: &str) -> MobileResult<UniversalRobotMigrationPayload> {
    let parts: Vec<&str> = cleaned.split('.').collect();
    if parts.len() != 3 || parts[0] != FEISHU_MIGRATION_PREFIX {
        return Err(MobileError::InvalidInput(
            "Invalid Feishu migration code format".into(),
        ));
    }
    let b64 = parts[1];
    let got_sum = parts[2].to_ascii_lowercase();
    let want_sum = compute_checksum(FEISHU_MIGRATION_PREFIX, b64);
    if got_sum != want_sum {
        return Err(MobileError::InvalidInput(
            "Feishu migration code checksum mismatch".into(),
        ));
    }
    let raw_bytes = URL_SAFE_NO_PAD
        .decode(b64)
        .map_err(|e| MobileError::InvalidInput(format!("Invalid legacy Feishu base64: {e}")))?;
    let parsed: serde_json::Value = serde_json::from_slice(&raw_bytes)
        .map_err(|e| MobileError::InvalidInput(format!("Invalid legacy Feishu JSON: {e}")))?;
    let app_id = parsed
        .get("app_id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let app_secret = parsed
        .get("app_secret")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if app_id.is_empty() || app_secret.is_empty() {
        return Err(MobileError::InvalidInput(
            "Legacy Feishu migration code missing app_id or app_secret".into(),
        ));
    }
    let owner_id = parsed
        .get("owner_id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let allow_from = normalize_allow_from_with_owner(
        owner_id,
        parsed
            .get("allow_from")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default(),
    );
    let platform = if parsed.get("platform").and_then(serde_json::Value::as_str) == Some("lark") {
        MobilePlatformType::Lark
    } else {
        MobilePlatformType::Feishu
    };
    Ok(UniversalRobotMigrationPayload {
        v: 1,
        kind: "universal_robot".to_owned(),
        platform,
        name: parsed
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        work_dir: None,
        owner_id: (!owner_id.is_empty()).then(|| owner_id.to_owned()),
        allow_from: (!allow_from.is_empty()).then_some(allow_from),
        admin_from: parsed
            .get("admin_from")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        feishu: Some(FeishuMigrationCredentials {
            app_id: app_id.to_owned(),
            app_secret: app_secret.to_owned(),
            domain: parsed
                .get("domain")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        }),
        weixin: None,
        dingtalk: None,
        wecom: None,
        qqbot: None,
    })
}

fn compute_checksum(prefix: &str, b64: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prefix.as_bytes());
    hasher.update(b".");
    hasher.update(b64.as_bytes());
    let hex_digest = hex::encode(hasher.finalize());
    hex_digest.chars().take(8).collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_universal_and_legacy_feishu_migration_codes() {
        let robot = MobileRobotConfig {
            id: "bot_1".into(),
            name: "My Feishu Bot".into(),
            platform: MobilePlatformType::Feishu,
            enabled: true,
            owner_id: "ou_owner".into(),
            allow_from: "ou_guest, ou_owner".into(),
            admin_from: None,
            user_names: None,
            feishu: Some(FeishuCredentials {
                app_id: "cli_123".into(),
                app_secret: "sec_456".into(),
                domain: None,
            }),
            weixin: None,
            dingtalk: None,
            wecom: None,
            qqbot: None,
            created_at: 1,
            updated_at: 1,
        };
        let code = encode_robot_migration_code(&robot).unwrap();
        assert!(code.starts_with("AL-ROBOT-1."));
        let decoded = decode_migration_code(&code).unwrap();
        assert_eq!(decoded.platform, MobilePlatformType::Feishu);
        assert_eq!(decoded.allow_from.as_deref(), Some("ou_owner,ou_guest"));
        assert_eq!(decoded.feishu.as_ref().unwrap().app_id, "cli_123");

        // Legacy AL-FEISHU-1 compatibility
        let legacy_json = r#"{"app_id":"cli_old","app_secret":"sec_old","owner_id":"ou_1"}"#;
        let b64 = URL_SAFE_NO_PAD.encode(legacy_json.as_bytes());
        let sum = compute_checksum(FEISHU_MIGRATION_PREFIX, &b64);
        let legacy_code = format!("{FEISHU_MIGRATION_PREFIX}.{b64}.{sum}");
        let legacy_decoded = decode_migration_code(&legacy_code).unwrap();
        assert_eq!(legacy_decoded.platform, MobilePlatformType::Feishu);
        assert_eq!(legacy_decoded.feishu.unwrap().app_id, "cli_old");

        // Tampered checksum fails
        assert!(decode_migration_code(&format!("{code}x")).is_err());
    }
}
