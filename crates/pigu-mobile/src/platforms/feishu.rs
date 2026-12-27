//! Feishu / Lark WebSocket long-connection connector with native binary PBBP2 Protobuf framing.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::{SinkExt as _, StreamExt as _};
use pigu_schema::mobile::{FeishuCredentials, MobileConnectionState, MobilePlatformType};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::error::{MobileError, MobileResult};
use crate::platforms::{
    ConnectorStatusCell, InboundAudio, InboundFile, InboundMessage, InboundTx, MobileCard,
    OutboundSink, build_multipart_body, guess_mime_from_name, split_text_chunks,
};
use crate::qr::{FEISHU_OPEN_BASE_URL, LARK_OPEN_BASE_URL};

/// One key/value header inside a Feishu PBBP2 binary frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pbbp2Header {
    /// Header name (`type`, `message_id`, `sum`, `seq`, etc.).
    pub key: String,
    /// Header value.
    pub value: String,
}

/// Feishu long-connection binary PBBP2 Protobuf frame.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Pbbp2Frame {
    /// Sequence identifier (field 1).
    pub seq_id: u64,
    /// Log identifier (field 2).
    pub log_id: u64,
    /// Service ID (field 3).
    pub service: u32,
    /// Method (`0` = control/ping, `1` = data/event) (field 4).
    pub method: u32,
    /// Frame headers (field 5, repeated).
    pub headers: Vec<Pbbp2Header>,
    /// Payload encoding (field 6).
    pub payload_encoding: String,
    /// Payload type (field 7).
    pub payload_type: String,
    /// Raw payload bytes (field 8).
    pub payload: Vec<u8>,
    /// String log ID (field 9).
    pub log_id_new: String,
}

impl Pbbp2Frame {
    /// Looks up a header value by key.
    #[must_use]
    pub fn header(&self, key: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|h| h.key == key)
            .map(|h| h.value.as_str())
    }
}

fn encode_varint(mut v: u64, out: &mut Vec<u8>) {
    while v >= 0x80 {
        let byte = u8::try_from((v & 0x7f) | 0x80).unwrap_or(0x80);
        out.push(byte);
        v >>= 7;
    }
    out.push(u8::try_from(v & 0x7f).unwrap_or(0));
}

fn decode_varint(buf: &[u8], mut pos: usize) -> (u64, usize) {
    let mut result = 0u64;
    let mut shift = 0u32;
    while pos < buf.len() {
        let byte = buf[pos];
        pos += 1;
        if shift < 64 {
            result |= u64::from(byte & 0x7f) << shift;
        }
        if (byte & 0x80) == 0 {
            return (result, pos);
        }
        shift = shift.saturating_add(7);
    }
    (result, pos)
}

fn encode_len_delimited(tag: u64, bytes: &[u8], out: &mut Vec<u8>) {
    encode_varint(tag, out);
    encode_varint(u64::try_from(bytes.len()).unwrap_or(0), out);
    out.extend_from_slice(bytes);
}

fn encode_header(header: &Pbbp2Header) -> Vec<u8> {
    let mut buf = Vec::with_capacity(header.key.len() + header.value.len() + 8);
    encode_len_delimited(0x0a, header.key.as_bytes(), &mut buf);
    encode_len_delimited(0x12, header.value.as_bytes(), &mut buf);
    buf
}

fn decode_header(buf: &[u8]) -> Pbbp2Header {
    let mut pos = 0usize;
    let mut key = String::new();
    let mut value = String::new();
    while pos < buf.len() {
        let (tag, next) = decode_varint(buf, pos);
        pos = next;
        let field_num = tag >> 3;
        let wire_type = tag & 0x07;
        match wire_type {
            2 => {
                let (len, after_len) = decode_varint(buf, pos);
                pos = after_len;
                let n = usize::try_from(len).unwrap_or(0);
                let end = pos.saturating_add(n).min(buf.len());
                let slice = &buf[pos..end];
                pos = end;
                if field_num == 1 {
                    key = String::from_utf8_lossy(slice).into_owned();
                } else if field_num == 2 {
                    value = String::from_utf8_lossy(slice).into_owned();
                }
            }
            0 => {
                let (_, after) = decode_varint(buf, pos);
                pos = after;
            }
            1 => pos = pos.saturating_add(8),
            5 => pos = pos.saturating_add(4),
            _ => break,
        }
    }
    Pbbp2Header { key, value }
}

/// Encodes a [`Pbbp2Frame`] into binary Protobuf bytes.
#[must_use]
pub fn encode_pbbp2_frame(frame: &Pbbp2Frame) -> Vec<u8> {
    let mut out = Vec::with_capacity(frame.payload.len() + 64);
    if frame.seq_id != 0 {
        encode_varint(0x08, &mut out);
        encode_varint(frame.seq_id, &mut out);
    }
    if frame.log_id != 0 {
        encode_varint(0x10, &mut out);
        encode_varint(frame.log_id, &mut out);
    }
    if frame.service != 0 {
        encode_varint(0x18, &mut out);
        encode_varint(u64::from(frame.service), &mut out);
    }
    if frame.method != 0 {
        encode_varint(0x20, &mut out);
        encode_varint(u64::from(frame.method), &mut out);
    }
    for header in &frame.headers {
        let hbytes = encode_header(header);
        encode_len_delimited(0x2a, &hbytes, &mut out);
    }
    if !frame.payload_encoding.is_empty() {
        encode_len_delimited(0x32, frame.payload_encoding.as_bytes(), &mut out);
    }
    if !frame.payload_type.is_empty() {
        encode_len_delimited(0x3a, frame.payload_type.as_bytes(), &mut out);
    }
    if !frame.payload.is_empty() {
        encode_len_delimited(0x42, &frame.payload, &mut out);
    }
    if !frame.log_id_new.is_empty() {
        encode_len_delimited(0x4a, frame.log_id_new.as_bytes(), &mut out);
    }
    out
}

/// Decodes a binary Protobuf buffer into a [`Pbbp2Frame`].
#[must_use]
pub fn decode_pbbp2_frame(buf: &[u8]) -> Pbbp2Frame {
    let mut pos = 0usize;
    let mut frame = Pbbp2Frame::default();
    while pos < buf.len() {
        let (tag, next) = decode_varint(buf, pos);
        pos = next;
        let field_num = tag >> 3;
        let wire_type = tag & 0x07;
        match wire_type {
            0 => {
                let (val, after) = decode_varint(buf, pos);
                pos = after;
                match field_num {
                    1 => frame.seq_id = val,
                    2 => frame.log_id = val,
                    3 => frame.service = u32::try_from(val).unwrap_or(0),
                    4 => frame.method = u32::try_from(val).unwrap_or(0),
                    _ => {}
                }
            }
            2 => {
                let (len, after_len) = decode_varint(buf, pos);
                pos = after_len;
                let n = usize::try_from(len).unwrap_or(0);
                let end = pos.saturating_add(n).min(buf.len());
                let slice = &buf[pos..end];
                pos = end;
                match field_num {
                    5 => frame.headers.push(decode_header(slice)),
                    6 => frame.payload_encoding = String::from_utf8_lossy(slice).into_owned(),
                    7 => frame.payload_type = String::from_utf8_lossy(slice).into_owned(),
                    8 => frame.payload = slice.to_vec(),
                    9 => frame.log_id_new = String::from_utf8_lossy(slice).into_owned(),
                    _ => {}
                }
            }
            1 => pos = pos.saturating_add(8),
            5 => pos = pos.saturating_add(4),
            _ => break,
        }
    }
    frame
}

#[derive(Clone)]
struct FeishuApiClient {
    http: reqwest::Client,
    open_base: String,
    app_id: String,
    app_secret: String,
    token_cache: Arc<Mutex<Option<(String, Instant)>>>,
}

impl FeishuApiClient {
    fn new(http: reqwest::Client, platform: MobilePlatformType, creds: &FeishuCredentials) -> Self {
        let default_base = if platform == MobilePlatformType::Lark {
            LARK_OPEN_BASE_URL
        } else {
            FEISHU_OPEN_BASE_URL
        };
        let open_base = creds
            .domain
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_base)
            .trim_end_matches('/')
            .to_owned();
        Self {
            http,
            open_base,
            app_id: creds.app_id.trim().to_owned(),
            app_secret: creds.app_secret.trim().to_owned(),
            token_cache: Arc::new(Mutex::new(None)),
        }
    }

    async fn tenant_access_token(&self) -> MobileResult<String> {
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
            .post(format!(
                "{}/open-apis/auth/v3/tenant_access_token/internal",
                self.open_base
            ))
            .timeout(Duration::from_secs(15))
            .json(&json!({
                "app_id": self.app_id,
                "app_secret": self.app_secret,
            }))
            .send()
            .await
            .map_err(|e| MobileError::Transport(format!("Feishu token request failed: {e}")))?;
        let data: Value = resp
            .json()
            .await
            .map_err(|e| MobileError::Transport(format!("Feishu token response invalid: {e}")))?;
        if data.get("code").and_then(Value::as_i64) != Some(0) {
            let msg = data.get("msg").and_then(Value::as_str).unwrap_or("unknown");
            return Err(MobileError::Transport(format!("Feishu auth error: {msg}")));
        }
        let token = data
            .get("tenant_access_token")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let expire_secs = data
            .get("expire")
            .and_then(Value::as_u64)
            .unwrap_or(7200)
            .saturating_sub(120);
        let mut guard = self.token_cache.lock().await;
        *guard = Some((
            token.clone(),
            Instant::now() + Duration::from_secs(expire_secs),
        ));
        Ok(token)
    }

    async fn fetch_ws_endpoint(&self) -> MobileResult<(String, u64)> {
        let resp = self
            .http
            .post(format!("{}/callback/ws/endpoint", self.open_base))
            .timeout(Duration::from_secs(15))
            .json(&json!({
                "AppID": self.app_id,
                "AppSecret": self.app_secret,
            }))
            .send()
            .await
            .map_err(|e| MobileError::Transport(format!("Feishu ws endpoint failed: {e}")))?;
        let data: Value = resp
            .json()
            .await
            .map_err(|e| MobileError::Transport(format!("Feishu ws endpoint invalid: {e}")))?;
        if data.get("code").and_then(Value::as_i64) != Some(0) {
            let msg = data.get("msg").and_then(Value::as_str).unwrap_or("unknown");
            return Err(MobileError::Transport(format!(
                "Feishu ws endpoint error: {msg}"
            )));
        }
        let url = data
            .pointer("/data/URL")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if url.is_empty() {
            return Err(MobileError::Transport(
                "Feishu ws endpoint returned empty URL".into(),
            ));
        }
        let ping_secs = data
            .pointer("/data/ClientConfig/PingInterval")
            .and_then(Value::as_u64)
            .filter(|&v| v > 0)
            .unwrap_or(120);
        Ok((url, ping_secs))
    }

    async fn send_message(
        &self,
        chat_id: &str,
        reply_to_msg_id: Option<&str>,
        msg_type: &str,
        content_json: String,
    ) -> MobileResult<Option<String>> {
        let token = self.tenant_access_token().await?;
        let (url, body) = if let Some(msg_id) = reply_to_msg_id.filter(|s| !s.is_empty()) {
            (
                format!("{}/open-apis/im/v1/messages/{msg_id}/reply", self.open_base),
                json!({ "msg_type": msg_type, "content": content_json }),
            )
        } else {
            (
                format!(
                    "{}/open-apis/im/v1/messages?receive_id_type=chat_id",
                    self.open_base
                ),
                json!({
                    "receive_id": chat_id,
                    "msg_type": msg_type,
                    "content": content_json,
                }),
            )
        };
        let resp = self
            .http
            .post(&url)
            .bearer_auth(&token)
            .timeout(Duration::from_secs(15))
            .json(&body)
            .send()
            .await
            .map_err(|e| MobileError::Transport(format!("Feishu send failed: {e}")))?;
        let status = resp.status();
        let txt = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(MobileError::Transport(format!(
                "Feishu send returned HTTP {status}: {txt}"
            )));
        }
        let sent_id = serde_json::from_str::<Value>(&txt).ok().and_then(|v| {
            v.pointer("/data/message_id")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        });
        Ok(sent_id)
    }

    async fn patch_card_message(&self, message_id: &str, card_json: String) -> MobileResult<()> {
        let token = self.tenant_access_token().await?;
        let resp = self
            .http
            .patch(format!(
                "{}/open-apis/im/v1/messages/{message_id}",
                self.open_base
            ))
            .bearer_auth(&token)
            .timeout(Duration::from_secs(15))
            .json(&json!({ "content": card_json }))
            .send()
            .await
            .map_err(|e| MobileError::Transport(format!("Feishu patch card failed: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            return Err(MobileError::Transport(format!(
                "Feishu patch card HTTP {status}: {txt}"
            )));
        }
        Ok(())
    }

    async fn download_message_resource(
        &self,
        message_id: &str,
        file_key: &str,
        resource_type: &str,
    ) -> Option<(Vec<u8>, String)> {
        let token = self.tenant_access_token().await.ok()?;
        let resp = self
            .http
            .get(format!(
                "{}/open-apis/im/v1/messages/{message_id}/resources/{file_key}?type={resource_type}",
                self.open_base
            ))
            .bearer_auth(&token)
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
            .filter(|s| !s.is_empty())
            .unwrap_or(if resource_type == "image" {
                "image/png"
            } else {
                "application/octet-stream"
            })
            .to_owned();
        let bytes = resp.bytes().await.ok()?.to_vec();
        if bytes.is_empty() || bytes.len() > 25 * 1024 * 1024 {
            return None;
        }
        Some((bytes, mime))
    }

    async fn upload_image(
        &self,
        file_name: &str,
        mime_type: &str,
        data: &[u8],
    ) -> MobileResult<String> {
        let token = self.tenant_access_token().await?;
        let boundary = format!("pigu-feishu-{}", Uuid::new_v4().simple());
        let body = build_multipart_body(
            &boundary,
            &[("image_type", "message")],
            "image",
            file_name,
            mime_type,
            data,
        );
        let resp = self
            .http
            .post(format!("{}/open-apis/im/v1/images", self.open_base))
            .bearer_auth(&token)
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .timeout(Duration::from_secs(30))
            .body(body)
            .send()
            .await
            .map_err(|e| MobileError::Transport(format!("Feishu image upload failed: {e}")))?;
        let val: Value = resp.json().await.map_err(|e| {
            MobileError::Transport(format!("Feishu image upload JSON invalid: {e}"))
        })?;
        val.pointer("/data/image_key")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .ok_or_else(|| MobileError::Transport(format!("Feishu image upload error: {val}")))
    }

    async fn upload_file(
        &self,
        file_name: &str,
        mime_type: &str,
        data: &[u8],
    ) -> MobileResult<String> {
        let token = self.tenant_access_token().await?;
        let boundary = format!("pigu-feishu-{}", Uuid::new_v4().simple());
        let body = build_multipart_body(
            &boundary,
            &[("file_type", "stream"), ("file_name", file_name)],
            "file",
            file_name,
            mime_type,
            data,
        );
        let resp = self
            .http
            .post(format!("{}/open-apis/im/v1/files", self.open_base))
            .bearer_auth(&token)
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .timeout(Duration::from_secs(30))
            .body(body)
            .send()
            .await
            .map_err(|e| MobileError::Transport(format!("Feishu file upload failed: {e}")))?;
        let val: Value = resp
            .json()
            .await
            .map_err(|e| MobileError::Transport(format!("Feishu file upload JSON invalid: {e}")))?;
        val.pointer("/data/file_key")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .ok_or_else(|| MobileError::Transport(format!("Feishu file upload error: {val}")))
    }
}

struct FeishuSink {
    api: FeishuApiClient,
    chat_id: String,
    message_id: Option<String>,
    progress_card_id: Mutex<Option<String>>,
}

#[async_trait]
impl OutboundSink for FeishuSink {
    async fn send_card(&self, card: &MobileCard) -> MobileResult<()> {
        let card_obj = json!({
            "schema": "2.0",
            "config": { "wide_screen_mode": true },
            "header": {
                "title": { "tag": "plain_text", "content": card.title },
                "template": card.color.as_deref().unwrap_or("blue")
            },
            "body": {
                "elements": [{
                    "tag": "markdown",
                    "content": card.markdown
                }]
            }
        });
        let card_str = card_obj.to_string();
        let existing_progress = self.progress_card_id.lock().await.take();
        if let Some(pid) = existing_progress
            && self
                .api
                .patch_card_message(&pid, card_str.clone())
                .await
                .is_ok()
        {
            return Ok(());
        }
        let _ = self
            .api
            .send_message(
                &self.chat_id,
                self.message_id.as_deref(),
                "interactive",
                card_str,
            )
            .await?;
        Ok(())
    }

    async fn send_progress(&self, text: &str) -> MobileResult<()> {
        let card_obj = json!({
            "schema": "2.0",
            "config": { "wide_screen_mode": true },
            "header": {
                "title": { "tag": "plain_text", "content": "Pigu 处理中..." },
                "template": "grey"
            },
            "body": {
                "elements": [{
                    "tag": "markdown",
                    "content": text
                }]
            }
        });
        let card_str = card_obj.to_string();
        let existing = self.progress_card_id.lock().await.clone();
        if let Some(pid) = existing {
            let _ = self.api.patch_card_message(&pid, card_str).await;
            return Ok(());
        }
        if let Ok(Some(sent_id)) = self
            .api
            .send_message(
                &self.chat_id,
                self.message_id.as_deref(),
                "interactive",
                card_str,
            )
            .await
        {
            *self.progress_card_id.lock().await = Some(sent_id);
        }
        Ok(())
    }

    async fn send_text(&self, text: &str) -> MobileResult<()> {
        for chunk in split_text_chunks(text, 3500) {
            let content = json!({ "text": chunk }).to_string();
            let _ = self
                .api
                .send_message(&self.chat_id, self.message_id.as_deref(), "text", content)
                .await?;
        }
        Ok(())
    }

    async fn send_file(&self, file_name: &str, mime_type: &str, data: &[u8]) -> MobileResult<()> {
        let mime = guess_mime_from_name(file_name, mime_type);
        if mime.starts_with("image/") {
            if let Ok(image_key) = self.api.upload_image(file_name, &mime, data).await {
                let _ = self
                    .api
                    .send_message(
                        &self.chat_id,
                        self.message_id.as_deref(),
                        "image",
                        json!({ "image_key": image_key }).to_string(),
                    )
                    .await?;
                return Ok(());
            }
        } else if let Ok(file_key) = self.api.upload_file(file_name, &mime, data).await {
            let _ = self
                .api
                .send_message(
                    &self.chat_id,
                    self.message_id.as_deref(),
                    "file",
                    json!({ "file_key": file_key }).to_string(),
                )
                .await?;
            return Ok(());
        }
        let summary = format!("Attachment `{file_name}` ({} bytes)", data.len());
        self.send_text(&summary).await
    }
}

/// Spawns the background Feishu / Lark WebSocket long-connection loop.
pub fn spawn_feishu_connector(
    robot_id: String,
    platform: MobilePlatformType,
    creds: FeishuCredentials,
    http: reqwest::Client,
    tx: InboundTx,
    status: ConnectorStatusCell,
    cancel: CancellationToken,
) {
    tokio::spawn(async move {
        let api = FeishuApiClient::new(http, platform, &creds);
        let mut seen = HashSet::<String>::new();
        let mut fragments: HashMap<String, Vec<Option<Vec<u8>>>> = HashMap::new();
        let mut backoff_secs = 2u64;

        while !cancel.is_cancelled() {
            status.set(MobileConnectionState::Connecting, None);
            let endpoint = match api.fetch_ws_endpoint().await {
                Ok(v) => v,
                Err(err) => {
                    warn!(robot_id = %robot_id, error = %err, "feishu ws endpoint fetch failed");
                    status.set(MobileConnectionState::Error, Some(err.to_string()));
                    tokio::select! {
                        () = cancel.cancelled() => break,
                        () = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                    }
                    backoff_secs = (backoff_secs * 2).min(60);
                    continue;
                }
            };

            let (ws_url, ping_secs) = endpoint;
            let service_id = url::Url::parse(&ws_url)
                .ok()
                .and_then(|u| {
                    u.query_pairs()
                        .find(|(k, _)| k == "service_id")
                        .and_then(|(_, v)| v.parse::<u32>().ok())
                })
                .unwrap_or(0);

            let ws_conn = connect_async(&ws_url).await;
            let (ws_stream, _) = match ws_conn {
                Ok(pair) => pair,
                Err(err) => {
                    warn!(robot_id = %robot_id, error = %err, "feishu websocket connect failed");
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
            let mut ping_interval = tokio::time::interval(Duration::from_secs(ping_secs.max(15)));
            ping_interval.tick().await;
            let mut seq = 1u64;

            loop {
                tokio::select! {
                    () = cancel.cancelled() => {
                        let _ = write.close().await;
                        break;
                    }
                    _ = ping_interval.tick() => {
                        seq = seq.saturating_add(1);
                        let ping = Pbbp2Frame {
                            seq_id: seq,
                            log_id: 0,
                            service: service_id,
                            method: 0,
                            headers: vec![Pbbp2Header { key: "type".into(), value: "ping".into() }],
                            ..Pbbp2Frame::default()
                        };
                        if write.send(WsMessage::Binary(encode_pbbp2_frame(&ping).into())).await.is_err() {
                            break;
                        }
                    }
                    incoming = read.next() => {
                        let Some(msg_res) = incoming else {
                            break;
                        };
                        let Ok(ws_msg) = msg_res else {
                            break;
                        };
                        if let WsMessage::Binary(bin) = ws_msg {
                            let frame = decode_pbbp2_frame(&bin);
                            if frame.method == 1 && matches!(frame.header("type"), Some("event" | "card")) {
                                // ACK immediately so Feishu does not retry.
                                let mut ack = frame.clone();
                                ack.payload = br#"{"code":200}"#.to_vec();
                                let _ = write
                                    .send(WsMessage::Binary(encode_pbbp2_frame(&ack).into()))
                                    .await;

                                // Reassemble multi-frame PBBP2 payloads (`sum` / `seq` headers).
                                let full_payload = reassemble_pbbp2_payload(&frame, &mut fragments);
                                if let Some(payload_bytes) = full_payload
                                    && let Ok(ev) = serde_json::from_slice::<Value>(&payload_bytes)
                                {
                                    handle_feishu_event(
                                        &robot_id,
                                        platform,
                                        &api,
                                        &ev,
                                        &mut seen,
                                        &tx,
                                    )
                                    .await;
                                }
                            } else {
                                debug!(robot_id = %robot_id, method = frame.method, "feishu control frame");
                            }
                        } else if matches!(ws_msg, WsMessage::Close(_)) {
                            break;
                        }
                    }
                }
            }
        }
        status.set(MobileConnectionState::Stopped, None);
    });
}

fn reassemble_pbbp2_payload(
    frame: &Pbbp2Frame,
    fragments: &mut HashMap<String, Vec<Option<Vec<u8>>>>,
) -> Option<Vec<u8>> {
    let sum = frame
        .header("sum")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(1);
    let seq = frame
        .header("seq")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    if sum <= 1 || sum > 64 || seq >= sum {
        return Some(frame.payload.clone());
    }
    let msg_id = frame.header("message_id").unwrap_or_default().to_owned();
    if msg_id.is_empty() {
        return Some(frame.payload.clone());
    }
    if fragments.len() > 256 {
        fragments.clear();
    }
    let slots = fragments
        .entry(msg_id.clone())
        .or_insert_with(|| vec![None; sum]);
    if slots.len() != sum {
        *slots = vec![None; sum];
    }
    slots[seq] = Some(frame.payload.clone());
    if slots.iter().all(Option::is_some) {
        let parts = fragments.remove(&msg_id)?;
        let mut combined = Vec::new();
        for p in parts.into_iter().flatten() {
            combined.extend_from_slice(&p);
        }
        return Some(combined);
    }
    None
}

fn strip_feishu_mentions(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(pos) = rest.find("@_user_") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 7..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        rest = &after[digits..];
    }
    out.push_str(rest);
    out.trim().to_owned()
}

async fn handle_feishu_event(
    robot_id: &str,
    platform: MobilePlatformType,
    api: &FeishuApiClient,
    ev: &Value,
    seen: &mut HashSet<String>,
    tx: &InboundTx,
) {
    let event_type = ev
        .pointer("/header/event_type")
        .and_then(Value::as_str)
        .unwrap_or_default();

    // Handle interactive card button actions (`card.action.trigger`).
    if event_type == "card.action.trigger" {
        let user_id = ev
            .pointer("/event/operator/open_id")
            .and_then(Value::as_str)
            .or_else(|| {
                ev.pointer("/event/operator/user_id")
                    .and_then(Value::as_str)
            })
            .unwrap_or_default()
            .to_owned();
        let chat_id = ev
            .pointer("/event/context/open_chat_id")
            .and_then(Value::as_str)
            .unwrap_or(&user_id)
            .to_owned();
        let msg_id = ev
            .pointer("/event/context/open_message_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let action_text = ev
            .pointer("/event/action/value/command")
            .or_else(|| ev.pointer("/event/action/value/text"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        if !user_id.is_empty() && !chat_id.is_empty() && !action_text.is_empty() {
            let sink: Arc<dyn OutboundSink> = Arc::new(FeishuSink {
                api: api.clone(),
                chat_id: chat_id.clone(),
                message_id: (!msg_id.is_empty()).then_some(msg_id.clone()),
                progress_card_id: Mutex::new(None),
            });
            let _ = tx
                .send(InboundMessage {
                    robot_id: robot_id.to_owned(),
                    platform,
                    session_key: format!("{}:{robot_id}:{chat_id}", platform.as_str()),
                    message_id: if msg_id.is_empty() {
                        Uuid::new_v4().to_string()
                    } else {
                        msg_id
                    },
                    user_id: user_id.clone(),
                    user_name: user_id,
                    chat_id,
                    text: action_text,
                    audio_attachments: Vec::new(),
                    file_attachments: Vec::new(),
                    sink,
                })
                .await;
        }
        return;
    }

    if event_type != "im.message.receive_v1" {
        return;
    }
    let message_id = ev
        .pointer("/event/message/message_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if !message_id.is_empty() && !seen.insert(message_id.clone()) {
        return;
    }
    if seen.len() > 2048 {
        seen.clear();
    }

    let chat_id = ev
        .pointer("/event/message/chat_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let user_id = ev
        .pointer("/event/sender/sender_id/open_id")
        .and_then(Value::as_str)
        .or_else(|| {
            ev.pointer("/event/sender/sender_id/user_id")
                .and_then(Value::as_str)
        })
        .unwrap_or_default()
        .to_owned();
    let msg_type = ev
        .pointer("/event/message/message_type")
        .and_then(Value::as_str)
        .unwrap_or("text");
    let raw_content = ev
        .pointer("/event/message/content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let parsed = serde_json::from_str::<Value>(raw_content).ok();

    let mut text = String::new();
    let mut audio_attachments = Vec::new();
    let mut file_attachments = Vec::new();

    match msg_type {
        "text" => {
            let raw = parsed
                .as_ref()
                .and_then(|v| v.get("text").and_then(Value::as_str))
                .unwrap_or(raw_content);
            text = strip_feishu_mentions(raw);
        }
        "image" => {
            if let Some(image_key) = parsed
                .as_ref()
                .and_then(|v| v.get("image_key").and_then(Value::as_str))
                && let Some((bytes, mime)) = api
                    .download_message_resource(&message_id, image_key, "image")
                    .await
            {
                file_attachments.push(InboundFile {
                    data: bytes,
                    mime_type: mime,
                    file_name: format!("{image_key}.png"),
                });
            }
        }
        "audio" => {
            if let Some(file_key) = parsed
                .as_ref()
                .and_then(|v| v.get("file_key").and_then(Value::as_str))
                && let Some((bytes, mime)) = api
                    .download_message_resource(&message_id, file_key, "file")
                    .await
            {
                let audio_mime = if mime == "application/octet-stream" {
                    "audio/ogg".to_owned()
                } else {
                    mime
                };
                audio_attachments.push(InboundAudio {
                    data: bytes,
                    mime_type: audio_mime,
                    file_name: format!("{file_key}.ogg"),
                });
            }
        }
        "file" => {
            if let Some(file_key) = parsed
                .as_ref()
                .and_then(|v| v.get("file_key").and_then(Value::as_str))
            {
                let file_name = parsed
                    .as_ref()
                    .and_then(|v| v.get("file_name").and_then(Value::as_str))
                    .unwrap_or("attachment.bin")
                    .to_owned();
                if let Some((bytes, mime)) = api
                    .download_message_resource(&message_id, file_key, "file")
                    .await
                {
                    let resolved_mime = guess_mime_from_name(&file_name, &mime);
                    file_attachments.push(InboundFile {
                        data: bytes,
                        mime_type: resolved_mime,
                        file_name,
                    });
                }
            }
        }
        "post" => {
            if let Some(val) = &parsed {
                let mut lines = Vec::new();
                if let Some(title) = val
                    .get("title")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    lines.push(title.trim().to_owned());
                }
                let content_rows = val.get("content").and_then(Value::as_array).or_else(|| {
                    val.as_object().and_then(|m| {
                        m.values()
                            .find_map(|lang| lang.get("content").and_then(Value::as_array))
                    })
                });
                if let Some(rows) = content_rows {
                    for row in rows {
                        let Some(elems) = row.as_array() else {
                            continue;
                        };
                        let mut line = String::new();
                        for elem in elems {
                            match elem.get("tag").and_then(Value::as_str) {
                                Some("text") => {
                                    if let Some(t) = elem.get("text").and_then(Value::as_str) {
                                        line.push_str(t);
                                    }
                                }
                                Some("a") => {
                                    let label = elem
                                        .get("text")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default();
                                    let href = elem
                                        .get("href")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default();
                                    if !label.is_empty() && !href.is_empty() {
                                        let _ = write!(line, "[{label}]({href})");
                                    } else {
                                        line.push_str(label);
                                    }
                                }
                                Some("img") => {
                                    if let Some(img_key) =
                                        elem.get("image_key").and_then(Value::as_str)
                                        && let Some((bytes, mime)) = api
                                            .download_message_resource(
                                                &message_id,
                                                img_key,
                                                "image",
                                            )
                                            .await
                                    {
                                        file_attachments.push(InboundFile {
                                            data: bytes,
                                            mime_type: mime,
                                            file_name: format!("{img_key}.png"),
                                        });
                                    }
                                }
                                _ => {}
                            }
                        }
                        let clean = strip_feishu_mentions(&line);
                        if !clean.is_empty() {
                            lines.push(clean);
                        }
                    }
                }
                text = lines.join("\n");
            }
        }
        _ => {
            let raw = parsed
                .as_ref()
                .and_then(|v| v.get("text").and_then(Value::as_str))
                .unwrap_or(raw_content);
            text = strip_feishu_mentions(raw);
        }
    }

    if chat_id.is_empty()
        || user_id.is_empty()
        || (text.trim().is_empty() && audio_attachments.is_empty() && file_attachments.is_empty())
    {
        return;
    }

    let sink: Arc<dyn OutboundSink> = Arc::new(FeishuSink {
        api: api.clone(),
        chat_id: chat_id.clone(),
        message_id: Some(message_id.clone()),
        progress_card_id: Mutex::new(None),
    });

    let _ = tx
        .send(InboundMessage {
            robot_id: robot_id.to_owned(),
            platform,
            session_key: format!("{}:{robot_id}:{chat_id}", platform.as_str()),
            message_id,
            user_id: user_id.clone(),
            user_name: user_id,
            chat_id,
            text,
            audio_attachments,
            file_attachments,
            sink,
        })
        .await;
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_pbbp2_binary_frame() {
        let frame = Pbbp2Frame {
            seq_id: 42,
            log_id: 9001,
            service: 7,
            method: 1,
            headers: vec![
                Pbbp2Header {
                    key: "type".into(),
                    value: "event".into(),
                },
                Pbbp2Header {
                    key: "message_id".into(),
                    value: "om_123".into(),
                },
            ],
            payload_encoding: "json".into(),
            payload_type: "im.message.receive_v1".into(),
            payload: br#"{"hello":"pigu"}"#.to_vec(),
            log_id_new: "log_abc".into(),
        };
        let encoded = encode_pbbp2_frame(&frame);
        let decoded = decode_pbbp2_frame(&encoded);
        assert_eq!(decoded, frame);
        assert_eq!(decoded.header("type"), Some("event"));
    }
}
