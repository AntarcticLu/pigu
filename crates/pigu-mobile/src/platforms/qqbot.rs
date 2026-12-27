//! QQ Official Bot Gateway WebSocket connector with passive reply `msg_seq` & URL defang fallback.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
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
    ConnectorStatusCell, InboundAudio, InboundFile, InboundMessage, InboundTx, MobileCard,
    OutboundSink, guess_mime_from_name, split_text_chunks,
};

const QQ_TOKEN_URL: &str = "https://bots.qq.com/app/getAppAccessToken";
const QQ_PROD_API_BASE: &str = "https://api.sgroup.qq.com";
const QQ_SANDBOX_API_BASE: &str = "https://sandbox.api.sgroup.qq.com";
/// `GROUP_AND_C2C_EVENT` intent bit (`1 << 25`).
const QQ_INTENTS_GROUP_AND_C2C: u64 = 1 << 25;

/// Defangs raw URLs and bare domain TLD dots for QQ Bot plain-text fallback where unverified links may be rejected.
#[must_use]
pub fn defang_qq_urls(input: &str) -> String {
    let mut out = input
        .replace("https://", "https[:]//")
        .replace("http://", "http[:]//");
    for tld in [".com", ".cn", ".net", ".org", ".io", ".dev", ".ai", ".app"] {
        let mut replaced = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(idx) = rest.find(tld) {
            let before = &rest[..idx];
            let prev_is_ident = before
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '-');
            let after_idx = idx + tld.len();
            let next_is_ident = rest[after_idx..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric());
            replaced.push_str(before);
            if prev_is_ident && !next_is_ident {
                replaced.push_str("[.]");
                replaced.push_str(&tld[1..]);
            } else {
                replaced.push_str(tld);
            }
            rest = &rest[after_idx..];
        }
        replaced.push_str(rest);
        out = replaced;
    }
    out
}

fn strip_qq_mentions(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("<@!") {
        out.push_str(&rest[..start]);
        if let Some(end) = rest[start..].find('>') {
            rest = &rest[start + end + 1..];
        } else {
            rest = &rest[start + 3..];
        }
    }
    out.push_str(rest);
    out.trim().to_owned()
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
    async fn send_file_media(
        &self,
        is_group: bool,
        openid: &str,
        msg_id: Option<&str>,
        msg_seq: u32,
        media: QQMediaPayload<'_>,
    ) -> MobileResult<()> {
        let token = self.access_token().await?;
        let file_type = if media.mime_type.starts_with("image/") {
            1
        } else if media.mime_type.starts_with("video/") {
            2
        } else if media.mime_type.starts_with("audio/") {
            3
        } else {
            4
        };
        let upload_url = if is_group {
            format!("{}/v2/groups/{openid}/files", self.api_base)
        } else {
            format!("{}/v2/users/{openid}/files", self.api_base)
        };
        let upload_resp = self
            .http
            .post(&upload_url)
            .header("Authorization", format!("QQBot {token}"))
            .timeout(Duration::from_secs(30))
            .json(&json!({
                "file_type": file_type,
                "file_data": BASE64.encode(media.data),
                "srv_send_msg": false,
            }))
            .send()
            .await
            .map_err(|e| MobileError::Transport(format!("QQ file upload failed: {e}")))?;
        let val: Value = upload_resp
            .json()
            .await
            .map_err(|e| MobileError::Transport(format!("QQ file upload invalid JSON: {e}")))?;
        let file_info = val
            .get("file_info")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                MobileError::Transport(format!(
                    "QQ file upload missing file_info for {}: {val}",
                    media.file_name
                ))
            })?;
        let send_url = if is_group {
            format!("{}/v2/groups/{openid}/messages", self.api_base)
        } else {
            format!("{}/v2/users/{openid}/messages", self.api_base)
        };
        let mut body = json!({
            "msg_type": 7,
            "media": { "file_info": file_info },
            "msg_seq": msg_seq,
        });
        if let Some(mid) = msg_id.filter(|s| !s.is_empty())
            && let Some(obj) = body.as_object_mut()
        {
            obj.insert("msg_id".to_owned(), Value::String(mid.to_owned()));
        }
        let resp = self
            .http
            .post(&send_url)
            .header("Authorization", format!("QQBot {token}"))
            .timeout(Duration::from_secs(15))
            .json(&body)
            .send()
            .await
            .map_err(|e| MobileError::Transport(format!("QQ media send failed: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let err_txt = resp.text().await.unwrap_or_default();
            return Err(MobileError::Transport(format!(
                "QQ media send returned HTTP {status}: {err_txt}"
            )));
        }
        Ok(())
    }
}

struct QQMediaPayload<'a> {
    file_name: &'a str,
    mime_type: &'a str,
    data: &'a [u8],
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

    async fn send_file(&self, file_name: &str, mime_type: &str, data: &[u8]) -> MobileResult<()> {
        let mime = guess_mime_from_name(file_name, mime_type);
        let next_seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        if self
            .api
            .send_file_media(
                self.is_group,
                &self.openid,
                self.msg_id.as_deref(),
                next_seq,
                QQMediaPayload {
                    file_name,
                    mime_type: &mime,
                    data,
                },
            )
            .await
            .is_ok()
        {
            return Ok(());
        }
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
        let mut seen = HashSet::<String>::new();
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
                                    let content_text = d
                                        .get("content")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default();
                                    let text = strip_qq_mentions(content_text);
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
                                    if let Some(ref mid) = msg_id
                                        && !seen.insert(mid.clone())
                                    {
                                        continue;
                                    }
                                    if seen.len() > 2048 {
                                        seen.clear();
                                    }
                                    let mut audio_attachments = Vec::new();
                                    let mut file_attachments = Vec::new();
                                    if let Some(atts) = d.get("attachments").and_then(Value::as_array) {
                                        for att in atts {
                                            let Some(att_url) = att
                                                .get("url")
                                                .and_then(Value::as_str)
                                                .filter(|s| s.starts_with("http"))
                                            else {
                                                continue;
                                            };
                                            let fname = att
                                                .get("filename")
                                                .and_then(Value::as_str)
                                                .unwrap_or("qq-attachment.bin")
                                                .to_owned();
                                            let ctype = att
                                                .get("content_type")
                                                .and_then(Value::as_str)
                                                .unwrap_or("application/octet-stream");
                                            if let Ok(resp) = api
                                                .http
                                                .get(att_url)
                                                .timeout(Duration::from_secs(30))
                                                .send()
                                                .await
                                                && resp.status().is_success()
                                                && let Ok(bytes) = resp.bytes().await
                                                && !bytes.is_empty()
                                                && bytes.len() <= 25 * 1024 * 1024
                                            {
                                                let mime = guess_mime_from_name(&fname, ctype);
                                                if mime.starts_with("audio/") {
                                                    audio_attachments.push(InboundAudio {
                                                        data: bytes.to_vec(),
                                                        mime_type: mime,
                                                        file_name: fname,
                                                    });
                                                } else {
                                                    file_attachments.push(InboundFile {
                                                        data: bytes.to_vec(),
                                                        mime_type: mime,
                                                        file_name: fname,
                                                    });
                                                }
                                            }
                                        }
                                    }
                                    if user_id.is_empty()
                                        || (text.is_empty()
                                            && audio_attachments.is_empty()
                                            && file_attachments.is_empty())
                                    {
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
                                            audio_attachments,
                                            file_attachments,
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
            "See https[:]//pigu[.]dev and http[:]//localhost:4096"
        );
    }
}
