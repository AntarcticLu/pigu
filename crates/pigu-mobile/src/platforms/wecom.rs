//! `WeCom` AI Bot WebSocket connector (`wss://openws.work.weixin.qq.com`).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt as _, StreamExt as _};
use pigu_schema::mobile::{MobileConnectionState, MobilePlatformType, WeComCredentials};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_util::sync::CancellationToken;
use tracing::warn;
use uuid::Uuid;

use crate::error::{MobileError, MobileResult};
use crate::platforms::{
    ConnectorStatusCell, InboundMessage, InboundTx, MobileCard, OutboundSink, split_text_chunks,
};

const WECOM_WS_URL: &str = "wss://openws.work.weixin.qq.com";

struct WeComWsSink {
    out_tx: mpsc::Sender<String>,
    req_id: String,
    chat_id: String,
}

#[async_trait]
impl OutboundSink for WeComWsSink {
    async fn send_card(&self, card: &MobileCard) -> MobileResult<()> {
        self.send_markdown(&card.render_markdown(), true).await
    }

    async fn send_text(&self, text: &str) -> MobileResult<()> {
        for chunk in split_text_chunks(text, 3500) {
            self.send_markdown(&chunk, true).await?;
        }
        Ok(())
    }

    async fn send_progress(&self, text: &str) -> MobileResult<()> {
        self.send_markdown(text, false).await
    }

    async fn send_file(&self, file_name: &str, _mime_type: &str, data: &[u8]) -> MobileResult<()> {
        self.send_text(&format!("Attachment `{file_name}` ({} bytes)", data.len()))
            .await
    }
}

impl WeComWsSink {
    async fn send_markdown(&self, content: &str, finish: bool) -> MobileResult<()> {
        let frame = if self.req_id.is_empty() {
            json!({
                "cmd": "aibot_send_msg",
                "headers": { "req_id": Uuid::new_v4().to_string() },
                "body": {
                    "chatid": self.chat_id,
                    "msgtype": "markdown",
                    "markdown": { "content": content }
                }
            })
        } else {
            json!({
                "cmd": "aibot_respond_msg",
                "headers": { "req_id": self.req_id },
                "body": {
                    "msgtype": "stream",
                    "stream": {
                        "id": self.req_id,
                        "finish": finish,
                        "content": content,
                    }
                }
            })
        };
        self.out_tx
            .send(frame.to_string())
            .await
            .map_err(|e| MobileError::Transport(format!("WeCom WS send channel closed: {e}")))
    }
}

/// Spawns the background `WeCom` AI Bot WebSocket loop.
pub fn spawn_wecom_connector(
    robot_id: String,
    creds: WeComCredentials,
    tx: InboundTx,
    status: ConnectorStatusCell,
    cancel: CancellationToken,
) {
    tokio::spawn(async move {
        let mut backoff_secs = 2u64;
        while !cancel.is_cancelled() {
            status.set(MobileConnectionState::Connecting, None);
            let (ws_stream, _) = match connect_async(WECOM_WS_URL).await {
                Ok(pair) => pair,
                Err(err) => {
                    warn!(robot_id = %robot_id, error = %err, "wecom websocket connect failed");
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
            let subscribe = json!({
                "cmd": "aibot_subscribe",
                "headers": { "req_id": Uuid::new_v4().to_string() },
                "body": {
                    "bot_id": creds.bot_id.trim(),
                    "secret": creds.secret.trim(),
                }
            });
            if let Err(err) = write
                .send(WsMessage::Text(subscribe.to_string().into()))
                .await
            {
                status.set(MobileConnectionState::Error, Some(err.to_string()));
                tokio::select! {
                    () = cancel.cancelled() => break,
                    () = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                }
                backoff_secs = (backoff_secs * 2).min(60);
                continue;
            }

            backoff_secs = 2;
            status.set(MobileConnectionState::Connected, None);
            let (out_tx, mut out_rx) = mpsc::channel::<String>(64);
            let mut ping_interval = tokio::time::interval(Duration::from_secs(30));
            ping_interval.tick().await;

            loop {
                tokio::select! {
                    () = cancel.cancelled() => {
                        let _ = write.close().await;
                        break;
                    }
                    _ = ping_interval.tick() => {
                        let ping = json!({
                            "cmd": "ping",
                            "headers": { "req_id": Uuid::new_v4().to_string() }
                        });
                        if write.send(WsMessage::Text(ping.to_string().into())).await.is_err() {
                            break;
                        }
                    }
                    Some(outbound) = out_rx.recv() => {
                        if write.send(WsMessage::Text(outbound.into())).await.is_err() {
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
                        let Ok(frame) = serde_json::from_str::<Value>(raw_txt.as_str()) else {
                            continue;
                        };
                        if frame.get("cmd").and_then(Value::as_str) != Some("aibot_msg_callback") {
                            continue;
                        }
                        let req_id = frame
                            .pointer("/headers/req_id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let body = frame.get("body").unwrap_or(&Value::Null);
                        let user_id = body
                            .pointer("/from/userid")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let chat_id = body
                            .get("chatid")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&user_id)
                            .to_owned();
                        let text = body
                            .pointer("/text/content")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or_default()
                            .to_owned();
                        if user_id.is_empty() || text.is_empty() {
                            continue;
                        }

                        let sink: Arc<dyn OutboundSink> = Arc::new(WeComWsSink {
                            out_tx: out_tx.clone(),
                            req_id: req_id.clone(),
                            chat_id: chat_id.clone(),
                        });
                        let _ = tx
                            .send(InboundMessage {
                                robot_id: robot_id.clone(),
                                platform: MobilePlatformType::Wecom,
                                session_key: format!("wecom:{robot_id}:{chat_id}"),
                                message_id: if req_id.is_empty() {
                                    Uuid::new_v4().to_string()
                                } else {
                                    req_id
                                },
                                user_id: user_id.clone(),
                                user_name: user_id,
                                chat_id,
                                text,
                                audio_attachments: Vec::new(),
                                file_attachments: Vec::new(),
                                sink,
                            })
                            .await;
                    }
                }
            }
        }
        status.set(MobileConnectionState::Stopped, None);
    });
}
