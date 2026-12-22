//! QQ Official Bot Gateway WebSocket connector with passive reply `msg_seq` & URL defang fallback.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::{SinkExt as _, StreamExt as _};
use pigu_schema::mobile::{MobileConnectionState, MobilePlatformType, QQBotCredentials};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_util::sync::CancellationToken;
use tracing::warn;
use uuid::Uuid;

use crate::error::{MobileError, MobileResult};
use crate::platforms::{
    ConnectorStatusCell, InboundMessage, InboundTx, MobileCard, OutboundSink, split_text_chunks,
};

const QQ_TOKEN_URL: &str = "https://bots.qq.com/app/getAppAccessToken";
const QQ_PROD_API_BASE: &str = "https://api.sgroup.qq.com";
const QQ_SANDBOX_API_BASE: &str = "https://sandbox.api.sgroup.qq.com";
/// `GROUP_AND_C2C_EVENT` intent bit (`1 << 25`).
const QQ_INTENTS_GROUP_AND_C2C: u64 = 1 << 25;

/// Defangs raw URLs for QQ Bot plain-text fallback where unverified URLs may be rejected.
#[must_use]
pub fn defang_qq_urls(input: &str) -> String {
    input
        .replace("https://", "https[:]//")
        .replace("http://", "http[:]//")
}

#[derive(Clone)]
struct QQApiClient {
    http: reqwest::Client,
    api_base: String,
    app_id: String,
    app_secret: String,
    token_cache: Arc<Mutex<Option<(String, Instant)>>>,
}

impl QQApiClient {
    fn new(http: reqwest::Client, creds: &QQBotCredentials) -> Self {
        let api_base = if creds.sandbox.unwrap_or(false) {
            QQ_SANDBOX_API_BASE
        } else {
            QQ_PROD_API_BASE
        };
        Self {
            http,
            api_base: api_base.to_owned(),
            app_id: creds.app_id.trim().to_owned(),
            app_secret: creds.app_secret.trim().to_owned(),
            token_cache: Arc::new(Mutex::new(None)),
        }
    }

    async fn access_token(&self) -> MobileResult<String> {
        {
            let guard = self.token_cache.lock().await;
            if let Some((tok, exp)) = guard.as_ref()
                && Instant::now() < *exp
            {
                return Ok(tok.clone());
            }
        }
        let resp = self
            .http
            .post(QQ_TOKEN_URL)
            .timeout(Duration::from_secs(15))
            .json(&json!({
                "appId": self.app_id,
                "clientSecret": self.app_secret,
            }))
            .send()
            .await
            .map_err(|e| MobileError::Transport(format!("QQ token request failed: {e}")))?;
        let data: Value = resp
            .json()
            .await
            .map_err(|e| MobileError::Transport(format!("QQ token invalid JSON: {e}")))?;
        let token = data
            .get("access_token")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if token.is_empty() {
            return Err(MobileError::Transport(format!(
                "QQ token missing access_token: {data}"
            )));
        }
        let expires_in = data
            .get("expires_in")
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
            })
            .unwrap_or(7200)
            .saturating_sub(120);
        let mut guard = self.token_cache.lock().await;
        *guard = Some((
            token.clone(),
            Instant::now() + Duration::from_secs(expires_in),
        ));
        Ok(token)
    }

    async fn gateway_url(&self) -> MobileResult<String> {
        let token = self.access_token().await?;
        let resp = self
            .http
            .get(format!("{}/gateway", self.api_base))
            .header("Authorization", format!("QQBot {token}"))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| MobileError::Transport(format!("QQ gateway request failed: {e}")))?;
        let data: Value = resp
            .json()
            .await
            .map_err(|e| MobileError::Transport(format!("QQ gateway invalid JSON: {e}")))?;
        let url = data
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if url.is_empty() {
            return Err(MobileError::Transport(format!(
                "QQ gateway missing url: {data}"
            )));
        }
        Ok(url)
    }

    async fn send_reply(
        &self,
        is_group: bool,
        openid: &str,
        msg_id: Option<&str>,
        msg_seq: u32,
        text: &str,
    ) -> MobileResult<()> {
        let token = self.access_token().await?;
        let endpoint = if is_group {
            format!("{}/v2/groups/{openid}/messages", self.api_base)
        } else {
            format!("{}/v2/users/{openid}/messages", self.api_base)
        };
        let mut body = json!({
            "content": text,
            "msg_type": 0,
            "msg_seq": msg_seq,
        });
        if let Some(mid) = msg_id.filter(|s| !s.is_empty())
            && let Some(obj) = body.as_object_mut()
        {
            obj.insert("msg_id".to_owned(), Value::String(mid.to_owned()));
        }
        let resp = self
            .http
            .post(&endpoint)
            .header("Authorization", format!("QQBot {token}"))
            .timeout(Duration::from_secs(15))
            .json(&body)
            .send()
            .await
            .map_err(|e| MobileError::Transport(format!("QQ send failed: {e}")))?;
        if resp.status().is_success() {
            return Ok(());
        }
        // Retry once with defanged URLs if QQ rejected raw URLs.
        let mut retry_body = body;
        if let Some(obj) = retry_body.as_object_mut() {
            obj.insert("content".to_owned(), Value::String(defang_qq_urls(text)));
            obj.insert("msg_seq".to_owned(), Value::from(msg_seq.saturating_add(1)));
        }
        let retry = self
            .http
            .post(&endpoint)
            .header("Authorization", format!("QQBot {token}"))
            .timeout(Duration::from_secs(15))
            .json(&retry_body)
            .send()
            .await
            .map_err(|e| MobileError::Transport(format!("QQ retry send failed: {e}")))?;
        if !retry.status().is_success() {
            let status = retry.status();
            let err_txt = retry.text().await.unwrap_or_default();
            return Err(MobileError::Transport(format!(
                "QQ send returned HTTP {status}: {err_txt}"
            )));
        }
        Ok(())
    }
}

struct QQSink {
    api: QQApiClient,
    is_group: bool,
    openid: String,
    msg_id: Option<String>,
    seq: AtomicU32,
}

#[async_trait]
impl OutboundSink for QQSink {
    async fn send_card(&self, card: &MobileCard) -> MobileResult<()> {
        self.send_text(&card.render_markdown()).await
    }

    async fn send_text(&self, text: &str) -> MobileResult<()> {
        for chunk in split_text_chunks(text, 1500) {
            let next_seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
            self.api
                .send_reply(
                    self.is_group,
                    &self.openid,
                    self.msg_id.as_deref(),
                    next_seq,
                    &chunk,
                )
                .await?;
        }
        Ok(())
    }

    async fn send_file(&self, file_name: &str, _mime_type: &str, data: &[u8]) -> MobileResult<()> {
        self.send_text(&format!("Attachment `{file_name}` ({} bytes)", data.len()))
            .await
    }
}

/// Spawns the background QQ Official Bot WebSocket Gateway loop.
pub fn spawn_qqbot_connector(
    robot_id: String,
    creds: QQBotCredentials,
    http: reqwest::Client,
    tx: InboundTx,
    status: ConnectorStatusCell,
    cancel: CancellationToken,
) {
    tokio::spawn(async move {
        let api = QQApiClient::new(http, &creds);
        let mut backoff_secs = 2u64;

        while !cancel.is_cancelled() {
            status.set(MobileConnectionState::Connecting, None);
            let gw_url = match api.gateway_url().await {
                Ok(u) => u,
                Err(err) => {
                    warn!(robot_id = %robot_id, error = %err, "qqbot gateway fetch failed");
                    status.set(MobileConnectionState::Error, Some(err.to_string()));
                    tokio::select! {
                        () = cancel.cancelled() => break,
                        () = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                    }
                    backoff_secs = (backoff_secs * 2).min(60);
                    continue;
                }
            };

            let (ws_stream, _) = match connect_async(&gw_url).await {
                Ok(pair) => pair,
                Err(err) => {
                    status.set(MobileConnectionState::Error, Some(err.to_string()));
                    tokio::select! {
                        () = cancel.cancelled() => break,
                        () = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                    }
                    backoff_secs = (backoff_secs * 2).min(60);
                    continue;
                }
            };

            let (mut write, mut read) = ws_stream.split();
            let mut last_seq: Option<u64> = None;
            let mut hb_ms = 41_250u64;
            let mut hb_interval = tokio::time::interval(Duration::from_millis(hb_ms));
            hb_interval.tick().await;
            let mut identified = false;

            loop {
                tokio::select! {
                    () = cancel.cancelled() => {
                        let _ = write.close().await;
                        break;
                    }
                    _ = hb_interval.tick(), if identified => {
                        let hb = json!({ "op": 1, "d": last_seq });
                        if write.send(WsMessage::Text(hb.to_string().into())).await.is_err() {
                            break;
                        }
                    }
                    incoming = read.next() => {
                        let Some(Ok(ws_msg)) = incoming else {
                            break;
                        };
                        let WsMessage::Text(raw_txt) = ws_msg else {
                            if matches!(ws_msg, WsMessage::Close(_)) {
                                break;
                            }
                            continue;
                        };
                        let Ok(payload) = serde_json::from_str::<Value>(raw_txt.as_str()) else {
                            continue;
                        };
                        if let Some(s) = payload.get("s").and_then(Value::as_u64) {
                            last_seq = Some(s);
                        }
                        let op = payload.get("op").and_then(Value::as_u64).unwrap_or(99);
                        match op {
                            10 => {
                                // Hello -> send Identify (Op 2)
                                if let Some(ms) = payload.pointer("/d/heartbeat_interval").and_then(Value::as_u64)
                                    && ms >= 5_000
                                {
                                    hb_ms = ms;
                                    hb_interval = tokio::time::interval(Duration::from_millis(hb_ms));
                                    hb_interval.tick().await;
                                }
                                let Ok(token) = api.access_token().await else {
                                    break;
                                };
                                let identify = json!({
                                    "op": 2,
                                    "d": {
                                        "token": format!("QQBot {token}"),
                                        "intents": QQ_INTENTS_GROUP_AND_C2C,
                                        "shard": [0, 1],
                                    }
                                });
                                if write.send(WsMessage::Text(identify.to_string().into())).await.is_err() {
                                    break;
                                }
                                identified = true;
                            }
                            0 => {
                                let event_t = payload.get("t").and_then(Value::as_str).unwrap_or_default();
                                if event_t == "READY" {
                                    backoff_secs = 2;
                                    status.set(MobileConnectionState::Connected, None);
                                } else if event_t == "C2C_MESSAGE_CREATE" || event_t == "GROUP_AT_MESSAGE_CREATE" {
                                    let d = payload.get("d").unwrap_or(&Value::Null);
                                    let is_group = event_t == "GROUP_AT_MESSAGE_CREATE";
                                    let text = d
                                        .get("content")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .unwrap_or_default()
                                        .to_owned();
                                    let user_id = d
                                        .pointer("/author/user_openid")
                                        .and_then(Value::as_str)
                                        .or_else(|| d.pointer("/author/member_openid").and_then(Value::as_str))
                                        .or_else(|| d.pointer("/author/id").and_then(Value::as_str))
                                        .unwrap_or_default()
                                        .to_owned();
                                    let openid = if is_group {
                                        d.get("group_openid")
                                            .and_then(Value::as_str)
                                            .unwrap_or(&user_id)
                                            .to_owned()
                                    } else {
                                        user_id.clone()
                                    };
                                    let msg_id = d
                                        .get("id")
                                        .and_then(Value::as_str)
                                        .map(str::to_owned);
                                    if text.is_empty() || user_id.is_empty() {
                                        continue;
                                    }
                                    let sink: Arc<dyn OutboundSink> = Arc::new(QQSink {
                                        api: api.clone(),
                                        is_group,
                                        openid: openid.clone(),
                                        msg_id: msg_id.clone(),
                                        seq: AtomicU32::new(0),
                                    });
                                    let _ = tx
                                        .send(InboundMessage {
                                            robot_id: robot_id.clone(),
                                            platform: MobilePlatformType::Qqbot,
                                            session_key: format!("qqbot:{robot_id}:{openid}"),
                                            message_id: msg_id.unwrap_or_else(|| Uuid::new_v4().to_string()),
                                            user_id: user_id.clone(),
                                            user_name: user_id,
                                            chat_id: openid,
                                            text,
                                            audio_attachments: Vec::new(),
                                            file_attachments: Vec::new(),
                                            sink,
                                        })
                                        .await;
                                }
                            }
                            7 | 9 => break, // Reconnect / Invalid Session
                            _ => {}
                        }
                    }
                }
            }
        }
        status.set(MobileConnectionState::Stopped, None);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defangs_http_and_https_urls_for_qq_plain_fallback() {
        assert_eq!(
            defang_qq_urls("See https://pigu.dev and http://localhost:4096"),
            "See https[:]//pigu.dev and http[:]//localhost:4096"
        );
    }
}
