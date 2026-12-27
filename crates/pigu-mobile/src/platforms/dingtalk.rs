//! `DingTalk` Stream WebSocket connector.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::{SinkExt as _, StreamExt as _};
use pigu_schema::mobile::{DingTalkCredentials, MobileConnectionState, MobilePlatformType};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_util::sync::CancellationToken;
use tracing::warn;
use uuid::Uuid;

use crate::error::{MobileError, MobileResult};
use crate::platforms::{
    ConnectorStatusCell, InboundFile, InboundMessage, InboundTx, MobileCard, OutboundSink,
    guess_mime_from_name, split_text_chunks,
};

const DINGTALK_GATEWAY_OPEN_URL: &str = "https://api.dingtalk.com/v1.0/gateway/connections/open";
const DINGTALK_OAUTH_TOKEN_URL: &str = "https://api.dingtalk.com/v1.0/oauth2/accessToken";
const DINGTALK_FILE_DOWNLOAD_URL: &str =
    "https://api.dingtalk.com/v1.0/robot/messageFiles/download";

#[derive(Clone)]
struct DingTalkApiClient {
    http: reqwest::Client,
    client_id: String,
    client_secret: String,
    token_cache: Arc<Mutex<Option<(String, Instant)>>>,
}

impl DingTalkApiClient {
    fn new(http: reqwest::Client, creds: &DingTalkCredentials) -> Self {
        Self {
            http,
            client_id: creds.client_id.trim().to_owned(),
            client_secret: creds.client_secret.trim().to_owned(),
            token_cache: Arc::new(Mutex::new(None)),
        }
    }

    async fn access_token(&self) -> Option<String> {
        {
            let guard = self.token_cache.lock().await;
            if let Some((tok, exp)) = guard.as_ref()
                && Instant::now() < *exp
            {
                return Some(tok.clone());
            }
        }
        let resp = self
            .http
            .post(DINGTALK_OAUTH_TOKEN_URL)
            .timeout(Duration::from_secs(15))
            .json(&json!({
                "appKey": self.client_id,
                "appSecret": self.client_secret,
            }))
            .send()
            .await
            .ok()?;
        let val: Value = resp.json().await.ok()?;
        let tok = val
            .get("accessToken")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())?
            .to_owned();
        let expire = val
            .get("expireIn")
            .and_then(Value::as_u64)
            .unwrap_or(7200)
            .saturating_sub(120);
        *self.token_cache.lock().await =
            Some((tok.clone(), Instant::now() + Duration::from_secs(expire)));
        Some(tok)
    }

    async fn download_robot_file(
        &self,
        download_code: &str,
        robot_code: &str,
    ) -> Option<(Vec<u8>, String)> {
        let token = self.access_token().await?;
        let resp = self
            .http
            .post(DINGTALK_FILE_DOWNLOAD_URL)
            .header("x-acs-dingtalk-access-token", token)
            .timeout(Duration::from_secs(15))
            .json(&json!({
                "downloadCode": download_code,
                "robotCode": if robot_code.is_empty() { &self.client_id } else { robot_code },
            }))
            .send()
            .await
            .ok()?;
        let val: Value = resp.json().await.ok()?;
        let dl_url = val
            .get("downloadUrl")
            .and_then(Value::as_str)
            .filter(|s| s.starts_with("http"))?;
        let file_resp = self
            .http
            .get(dl_url)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .ok()?;
        if !file_resp.status().is_success() {
            return None;
        }
        let mime = file_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next())
            .unwrap_or("application/octet-stream")
            .trim()
            .to_owned();
        let bytes = file_resp.bytes().await.ok()?.to_vec();
        if bytes.is_empty() || bytes.len() > 25 * 1024 * 1024 {
            return None;
        }
        Some((bytes, mime))
    }
}

struct DingTalkWebhookSink {
    http: reqwest::Client,
    session_webhook: String,
}

#[async_trait]
impl OutboundSink for DingTalkWebhookSink {
    async fn send_card(&self, card: &MobileCard) -> MobileResult<()> {
        self.send_markdown(&card.title, &card.markdown).await
    }

    async fn send_text(&self, text: &str) -> MobileResult<()> {
        for chunk in split_text_chunks(text, 3500) {
            self.send_markdown("Pigu", &chunk).await?;
        }
        Ok(())
    }

    async fn send_file(&self, file_name: &str, _mime_type: &str, data: &[u8]) -> MobileResult<()> {
        self.send_text(&format!("Attachment `{file_name}` ({} bytes)", data.len()))
            .await
    }
}

impl DingTalkWebhookSink {
    async fn send_markdown(&self, title: &str, markdown: &str) -> MobileResult<()> {
        if self.session_webhook.is_empty() {
            return Err(MobileError::Transport(
                "DingTalk message missing sessionWebhook".into(),
            ));
        }
        let resp = self
            .http
            .post(&self.session_webhook)
            .timeout(Duration::from_secs(15))
            .json(&json!({
                "msgtype": "markdown",
                "markdown": {
                    "title": if title.is_empty() { "Pigu" } else { title },
                    "text": markdown,
                }
            }))
            .send()
            .await
            .map_err(|e| MobileError::Transport(format!("DingTalk webhook failed: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            return Err(MobileError::Transport(format!(
                "DingTalk webhook HTTP {status}: {txt}"
            )));
        }
        Ok(())
    }
}

/// Spawns the background `DingTalk` Stream WebSocket loop.
pub fn spawn_dingtalk_connector(
    robot_id: String,
    creds: DingTalkCredentials,
    http: reqwest::Client,
    tx: InboundTx,
    status: ConnectorStatusCell,
    cancel: CancellationToken,
) {
    tokio::spawn(async move {
        let api = DingTalkApiClient::new(http.clone(), &creds);
        let mut seen = HashSet::<String>::new();
        let mut backoff_secs = 2u64;
        while !cancel.is_cancelled() {
            status.set(MobileConnectionState::Connecting, None);
            let open_resp = http
                .post(DINGTALK_GATEWAY_OPEN_URL)
                .timeout(Duration::from_secs(15))
                .json(&json!({
                    "clientId": creds.client_id.trim(),
                    "clientSecret": creds.client_secret.trim(),
                    "subscriptions": [{ "type": "CALLBACK", "topic": "/v1.0/im/bot/messages/get" }],
                    "ua": "pigu-mobile/1.0",
                }))
                .send()
                .await;

            let ws_url = match open_resp {
                Ok(resp) => match resp.json::<Value>().await {
                    Ok(v) => {
                        let ep = v
                            .get("endpoint")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let ticket = v.get("ticket").and_then(Value::as_str).unwrap_or_default();
                        if ep.is_empty() || ticket.is_empty() {
                            Err(format!(
                                "DingTalk gateway open missing endpoint/ticket: {v}"
                            ))
                        } else {
                            Ok(format!("{ep}?ticket={ticket}"))
                        }
                    }
                    Err(e) => Err(format!("DingTalk gateway JSON error: {e}")),
                },
                Err(e) => Err(format!("DingTalk gateway open failed: {e}")),
            };

            let ws_url = match ws_url {
                Ok(u) => u,
                Err(msg) => {
                    warn!(robot_id = %robot_id, error = %msg, "dingtalk gateway open failed");
                    status.set(MobileConnectionState::Error, Some(msg));
                    tokio::select! {
                        () = cancel.cancelled() => break,
                        () = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                    }
                    backoff_secs = (backoff_secs * 2).min(60);
                    continue;
                }
            };

            let (ws_stream, _) = match connect_async(&ws_url).await {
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

            backoff_secs = 2;
            status.set(MobileConnectionState::Connected, None);
            let (mut write, mut read) = ws_stream.split();

            loop {
                tokio::select! {
                    () = cancel.cancelled() => {
                        let _ = write.close().await;
                        break;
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
                        let Ok(frame) = serde_json::from_str::<Value>(raw_txt.as_str()) else {
                            continue;
                        };
                        let frame_type = frame.get("type").and_then(Value::as_str).unwrap_or_default();
                        let message_id = frame
                            .pointer("/headers/messageId")
                            .and_then(Value::as_str)
                            .unwrap_or_default();

                        if frame_type == "SYSTEM" {
                            let topic = frame.pointer("/headers/topic").and_then(Value::as_str).unwrap_or_default();
                            if topic == "ping" {
                                let ack = json!({
                                    "code": 200,
                                    "headers": {
                                        "contentType": "application/json",
                                        "messageId": message_id,
                                    },
                                    "message": "OK",
                                    "data": frame.get("data").cloned().unwrap_or(Value::String(String::new())),
                                });
                                let _ = write.send(WsMessage::Text(ack.to_string().into())).await;
                            }
                            continue;
                        }

                        if frame_type == "CALLBACK" {
                            // ACK callback frame immediately.
                            let ack = json!({
                                "code": 200,
                                "headers": {
                                    "contentType": "application/json",
                                    "messageId": message_id,
                                },
                                "message": "OK",
                                "data": "{}",
                            });
                            let _ = write.send(WsMessage::Text(ack.to_string().into())).await;

                            let payload_str = frame.get("data").and_then(Value::as_str).unwrap_or_default();
                            let Ok(data) = serde_json::from_str::<Value>(payload_str) else {
                                continue;
                            };
                            let dedup_id = data
                                .get("msgId")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .unwrap_or(message_id);
                            if !dedup_id.is_empty() && !seen.insert(dedup_id.to_owned()) {
                                continue;
                            }
                            if seen.len() > 2048 {
                                seen.clear();
                            }

                            let robot_code = data
                                .get("robotCode")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            let msgtype = data
                                .get("msgtype")
                                .and_then(Value::as_str)
                                .unwrap_or("text");
                            let mut text = String::new();
                            let mut file_attachments = Vec::new();
                            match msgtype {
                                "audio" => {
                                    text = data
                                        .pointer("/content/recognition")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .unwrap_or_default()
                                        .to_owned();
                                }
                                "picture" => {
                                    if let Some(code) = data
                                        .pointer("/content/downloadCode")
                                        .and_then(Value::as_str)
                                        && let Some((bytes, mime)) =
                                            api.download_robot_file(code, robot_code).await
                                    {
                                        file_attachments.push(InboundFile {
                                            data: bytes,
                                            mime_type: if mime == "application/octet-stream" {
                                                "image/png".to_owned()
                                            } else {
                                                mime
                                            },
                                            file_name: format!("dingtalk-{dedup_id}.png"),
                                        });
                                    }
                                }
                                "file" => {
                                    if let Some(code) = data
                                        .pointer("/content/downloadCode")
                                        .and_then(Value::as_str)
                                    {
                                        let file_name = data
                                            .pointer("/content/fileName")
                                            .and_then(Value::as_str)
                                            .unwrap_or("dingtalk-file.bin")
                                            .to_owned();
                                        if let Some((bytes, mime)) =
                                            api.download_robot_file(code, robot_code).await
                                        {
                                            let resolved = guess_mime_from_name(&file_name, &mime);
                                            file_attachments.push(InboundFile {
                                                data: bytes,
                                                mime_type: resolved,
                                                file_name,
                                            });
                                        }
                                    }
                                }
                                "richText" => {
                                    let mut segs = Vec::new();
                                    if let Some(arr) =
                                        data.pointer("/content/richText").and_then(Value::as_array)
                                    {
                                        for item in arr {
                                            if let Some(t) = item
                                                .get("text")
                                                .and_then(Value::as_str)
                                                .filter(|s| !s.trim().is_empty())
                                            {
                                                segs.push(t.trim().to_owned());
                                            }
                                            if let Some(code) = item
                                                .get("downloadCode")
                                                .and_then(Value::as_str)
                                                && let Some((bytes, mime)) =
                                                    api.download_robot_file(code, robot_code).await
                                            {
                                                file_attachments.push(InboundFile {
                                                    data: bytes,
                                                    mime_type: if mime == "application/octet-stream"
                                                    {
                                                        "image/png".to_owned()
                                                    } else {
                                                        mime
                                                    },
                                                    file_name: "dingtalk-rich.png".to_owned(),
                                                });
                                            }
                                        }
                                    }
                                    text = segs.join("\n");
                                }
                                _ => {
                                    text = data
                                        .pointer("/text/content")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .unwrap_or_default()
                                        .to_owned();
                                }
                            }
                            let user_id = data
                                .get("senderStaffId")
                                .and_then(Value::as_str)
                                .or_else(|| data.get("senderId").and_then(Value::as_str))
                                .unwrap_or_default()
                                .to_owned();
                            let user_name = data
                                .get("senderNick")
                                .and_then(Value::as_str)
                                .unwrap_or(&user_id)
                                .to_owned();
                            let chat_id = data
                                .get("conversationId")
                                .and_then(Value::as_str)
                                .unwrap_or(&user_id)
                                .to_owned();
                            let session_webhook = data
                                .get("sessionWebhook")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned();

                            if user_id.is_empty() || (text.is_empty() && file_attachments.is_empty())
                            {
                                continue;
                            }
                            let sink: Arc<dyn OutboundSink> = Arc::new(DingTalkWebhookSink {
                                http: http.clone(),
                                session_webhook,
                            });
                            let _ = tx
                                .send(InboundMessage {
                                    robot_id: robot_id.clone(),
                                    platform: MobilePlatformType::Dingtalk,
                                    session_key: format!("dingtalk:{robot_id}:{chat_id}"),
                                    message_id: if dedup_id.is_empty() {
                                        Uuid::new_v4().to_string()
                                    } else {
                                        dedup_id.to_owned()
                                    },
                                    user_id,
                                    user_name,
                                    chat_id,
                                    text,
                                    audio_attachments: Vec::new(),
                                    file_attachments,
                                    sink,
                                })
                                .await;
                        }
                    }
                }
            }
        }
        status.set(MobileConnectionState::Stopped, None);
    });
}
