//! `WeCom` AI Bot WebSocket connector (`wss://openws.work.weixin.qq.com`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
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
    ConnectorStatusCell, InboundFile, InboundMessage, InboundTx, MobileCard, OutboundSink,
    decrypt_aes_256_cbc, guess_mime_from_name, split_text_chunks,
};

const WECOM_WS_URL: &str = "wss://openws.work.weixin.qq.com";

struct WeComWsSink {
    out_tx: mpsc::Sender<String>,
    req_id: String,
    chat_id: String,
    used_reply: AtomicBool,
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
        let already_finished = self.used_reply.load(Ordering::Relaxed);
        let frame = if self.req_id.is_empty() || already_finished {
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
            if finish {
                self.used_reply.store(true, Ordering::Relaxed);
            }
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
    http: reqwest::Client,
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
            let sub_req_id = Uuid::new_v4().to_string();
            let subscribe = json!({
                "cmd": "aibot_subscribe",
                "headers": { "req_id": sub_req_id },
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

            let (out_tx, mut out_rx) = mpsc::channel::<String>(64);
            let mut ping_interval = tokio::time::interval(Duration::from_secs(30));
            ping_interval.tick().await;
            let mut subscribed = false;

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
                        let cmd = frame.get("cmd").and_then(Value::as_str).unwrap_or_default();
                        let ack_req_id = frame
                            .pointer("/headers/req_id")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        if !subscribed && (ack_req_id == sub_req_id || frame.get("errcode").is_some()) {
                            let errcode = frame
                                .get("errcode")
                                .or_else(|| frame.pointer("/body/errcode"))
                                .and_then(Value::as_i64)
                                .unwrap_or(0);
                            if errcode != 0 {
                                let errmsg = frame
                                    .get("errmsg")
                                    .or_else(|| frame.pointer("/body/errmsg"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("subscribe rejected");
                                status.set(
                                    MobileConnectionState::Error,
                                    Some(format!("WeCom subscribe failed ({errcode}): {errmsg}")),
                                );
                                break;
                            }
                            subscribed = true;
                            backoff_secs = 2;
                            status.set(MobileConnectionState::Connected, None);
                            continue;
                        }
                        if cmd != "aibot_msg_callback" {
                            continue;
                        }
                        if !subscribed {
                            subscribed = true;
                            backoff_secs = 2;
                            status.set(MobileConnectionState::Connected, None);
                        }
                        let req_id = ack_req_id.to_owned();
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
                        let msgtype = body.get("msgtype").and_then(Value::as_str).unwrap_or("text");
                        let mut text_parts = Vec::new();
                        let mut file_attachments = Vec::new();
                        match msgtype {
                            "text" => {
                                if let Some(t) = body
                                    .pointer("/text/content")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                {
                                    text_parts.push(t.to_owned());
                                }
                            }
                            "voice" => {
                                if let Some(t) = body
                                    .pointer("/voice/content")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                {
                                    text_parts.push(t.to_owned());
                                }
                            }
                            "image" => {
                                if let Some(url) = body.pointer("/image/url").and_then(Value::as_str) {
                                    let aeskey = body.pointer("/image/aeskey").and_then(Value::as_str);
                                    if let Some((bytes, mime)) =
                                        download_wecom_media(&http, url, aeskey, "image/png").await
                                    {
                                        file_attachments.push(InboundFile {
                                            data: bytes,
                                            mime_type: mime,
                                            file_name: "wecom-image.png".to_owned(),
                                        });
                                    }
                                }
                            }
                            "file" => {
                                if let Some(url) = body.pointer("/file/url").and_then(Value::as_str) {
                                    let aeskey = body.pointer("/file/aeskey").and_then(Value::as_str);
                                    let file_name = body
                                        .pointer("/file/name")
                                        .or_else(|| body.pointer("/file/filename"))
                                        .and_then(Value::as_str)
                                        .unwrap_or("wecom-file.bin")
                                        .to_owned();
                                    if let Some((bytes, mime)) =
                                        download_wecom_media(&http, url, aeskey, "application/octet-stream")
                                            .await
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
                            "mixed" => {
                                if let Some(items) = body
                                    .pointer("/mixed/msg_item")
                                    .and_then(Value::as_array)
                                {
                                    for item in items {
                                        if let Some(t) = item
                                            .pointer("/text/content")
                                            .and_then(Value::as_str)
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                        {
                                            text_parts.push(t.to_owned());
                                        }
                                        if let Some(url) =
                                            item.pointer("/image/url").and_then(Value::as_str)
                                        {
                                            let aeskey =
                                                item.pointer("/image/aeskey").and_then(Value::as_str);
                                            if let Some((bytes, mime)) =
                                                download_wecom_media(&http, url, aeskey, "image/png")
                                                    .await
                                            {
                                                file_attachments.push(InboundFile {
                                                    data: bytes,
                                                    mime_type: mime,
                                                    file_name: "wecom-mixed.png".to_owned(),
                                                });
                                            }
                                        }
                                    }
                                }
                            }
                            _ => {
                                if let Some(t) = body
                                    .pointer("/text/content")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                {
                                    text_parts.push(t.to_owned());
                                }
                            }
                        }
                        let text = text_parts.join("\n");
                        if user_id.is_empty() || (text.is_empty() && file_attachments.is_empty()) {
                            continue;
                        }

                        let sink: Arc<dyn OutboundSink> = Arc::new(WeComWsSink {
                            out_tx: out_tx.clone(),
                            req_id: req_id.clone(),
                            chat_id: chat_id.clone(),
                            used_reply: AtomicBool::new(false),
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
                                file_attachments,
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

async fn download_wecom_media(
    http: &reqwest::Client,
    url: &str,
    aeskey: Option<&str>,
    fallback_mime: &str,
) -> Option<(Vec<u8>, String)> {
    let resp = http
        .get(url)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let mime = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "application/octet-stream")
        .unwrap_or(fallback_mime)
        .to_owned();
    let raw = resp.bytes().await.ok()?.to_vec();
    if raw.is_empty() || raw.len() > 25 * 1024 * 1024 {
        return None;
    }
    if let Some(encoded_key) = aeskey.map(str::trim).filter(|s| !s.is_empty()) {
        let padded = match encoded_key.len() % 4 {
            2 => format!("{encoded_key}=="),
            3 => format!("{encoded_key}="),
            _ => encoded_key.to_owned(),
        };
        if let Ok(decoded) = BASE64.decode(&padded)
            && let Ok(key) = <[u8; 32]>::try_from(decoded.as_slice())
            && let Ok(iv) = <[u8; 16]>::try_from(&key[..16])
            && let Some(plain) = decrypt_aes_256_cbc(&raw, &key, &iv)
        {
            return Some((plain, mime));
        }
    }
    Some((raw, mime))
}
