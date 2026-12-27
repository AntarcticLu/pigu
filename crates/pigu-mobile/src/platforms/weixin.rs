//! Weixin `iLink` long-polling connector with AES-128-ECB CDN decryption.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use aes::Aes128;
use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockDecrypt as _, BlockEncrypt as _, KeyInit as _};
use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use pigu_schema::mobile::{MobileConnectionState, MobilePlatformType, WeixinCredentials};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tracing::warn;
use uuid::Uuid;

use crate::error::{MobileError, MobileResult};
use crate::platforms::{
    ConnectorStatusCell, InboundAudio, InboundFile, InboundMessage, InboundTx, MobileCard,
    OutboundSink, guess_mime_from_name, split_text_chunks,
};
use crate::qr::WEIXIN_DEFAULT_BASE_URL;

/// Parses a Weixin CDN AES-128 key from 32-char hex or base64 (16 raw bytes or base64-wrapped hex).
#[must_use]
pub fn parse_weixin_aes_key(raw_key: &str) -> Option<[u8; 16]> {
    let trimmed = raw_key.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.len() == 32
        && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
        && let Ok(bytes) = hex::decode(trimmed)
        && let Ok(arr) = <[u8; 16]>::try_from(bytes.as_slice())
    {
        return Some(arr);
    }
    if let Ok(decoded) = BASE64.decode(trimmed) {
        if let Ok(arr) = <[u8; 16]>::try_from(decoded.as_slice()) {
            return Some(arr);
        }
        if let Ok(utf8) = std::str::from_utf8(&decoded) {
            let inner = utf8.trim();
            if inner.len() == 32
                && inner.bytes().all(|b| b.is_ascii_hexdigit())
                && let Ok(bytes) = hex::decode(inner)
                && let Ok(arr) = <[u8; 16]>::try_from(bytes.as_slice())
            {
                return Some(arr);
            }
        }
    }
    None
}

/// Encrypts `plaintext` using AES-128-ECB with PKCS#7 padding.
#[must_use]
pub fn encrypt_aes_128_ecb(plaintext: &[u8], key: &[u8; 16]) -> Vec<u8> {
    let cipher = Aes128::new(GenericArray::from_slice(key));
    let pad_len = 16 - (plaintext.len() % 16);
    let pad_byte = u8::try_from(pad_len).unwrap_or(16);
    let mut buf = Vec::with_capacity(plaintext.len() + pad_len);
    buf.extend_from_slice(plaintext);
    buf.resize(plaintext.len() + pad_len, pad_byte);
    for chunk in buf.chunks_exact_mut(16) {
        let block = GenericArray::from_mut_slice(chunk);
        cipher.encrypt_block(block);
    }
    buf
}

/// Decrypts an AES-128-ECB + PKCS#7 padded payload; returns `None` if length or padding is invalid.
#[must_use]
pub fn decrypt_aes_128_ecb(ciphertext: &[u8], key: &[u8; 16]) -> Option<Vec<u8>> {
    if ciphertext.is_empty() || ciphertext.len() % 16 != 0 {
        return None;
    }
    let cipher = Aes128::new(GenericArray::from_slice(key));
    let mut buf = ciphertext.to_vec();
    for chunk in buf.chunks_exact_mut(16) {
        let block = GenericArray::from_mut_slice(chunk);
        cipher.decrypt_block(block);
    }
    let pad = usize::from(*buf.last()?);
    if pad == 0 || pad > 16 || pad > buf.len() {
        return None;
    }
    let split = buf.len() - pad;
    let expected = u8::try_from(pad).ok()?;
    if buf[split..].iter().any(|&b| b != expected) {
        return None;
    }
    buf.truncate(split);
    Some(buf)
}

fn random_wechat_uin() -> String {
    let bytes = Uuid::new_v4();
    let raw = bytes.as_bytes();
    let num = u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]);
    BASE64.encode(num.to_string().as_bytes())
}

#[derive(Clone)]
struct WeixinApiClient {
    http: reqwest::Client,
    base_url: String,
    token: String,
}

impl WeixinApiClient {
    fn new(http: reqwest::Client, creds: &WeixinCredentials) -> Self {
        let base_url = creds
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(WEIXIN_DEFAULT_BASE_URL)
            .trim_end_matches('/')
            .to_owned();
        Self {
            http,
            base_url,
            token: creds.token.trim().to_owned(),
        }
    }

    async fn post_json(
        &self,
        path: &str,
        mut body: Value,
        timeout_secs: u64,
    ) -> MobileResult<Value> {
        if let Some(obj) = body.as_object_mut() {
            obj.insert(
                "base_info".to_owned(),
                json!({ "channel_version": "pigu-mobile/1.0" }),
            );
        }
        let resp = self
            .http
            .post(format!("{}{path}", self.base_url))
            .header("AuthorizationType", "ilink_bot_token")
            .header("Authorization", format!("Bearer {}", self.token))
            .header("X-WECHAT-UIN", random_wechat_uin())
            .timeout(Duration::from_secs(timeout_secs))
            .json(&body)
            .send()
            .await
            .map_err(|e| MobileError::Transport(format!("Weixin request {path} failed: {e}")))?;
        let text = resp
            .text()
            .await
            .map_err(|e| MobileError::Transport(format!("Weixin read {path} failed: {e}")))?;
        serde_json::from_str::<Value>(&text)
            .map_err(|e| MobileError::Transport(format!("Weixin invalid JSON from {path}: {e}")))
    }

    async fn send_text(
        &self,
        to_user_id: &str,
        context_token: Option<&str>,
        text: &str,
    ) -> MobileResult<()> {
        for chunk in split_text_chunks(text, 2000) {
            let mut msg = json!({
                "from_user_id": "",
                "to_user_id": to_user_id,
                "client_id": format!("pigu-wx-{}", Uuid::new_v4().simple()),
                "message_type": 2,
                "message_state": 2,
                "item_list": [{ "type": 1, "text_item": { "text": chunk } }]
            });
            if let Some(ctx_tok) = context_token.filter(|s| !s.is_empty())
                && let Some(obj) = msg.as_object_mut()
            {
                obj.insert(
                    "context_token".to_owned(),
                    Value::String(ctx_tok.to_owned()),
                );
            }
            let resp = self
                .post_json("/ilink/bot/sendmessage", json!({ "msg": msg }), 20)
                .await?;
            if let Some(ret) = resp.get("ret").and_then(Value::as_i64)
                && ret != 0
            {
                let errmsg = resp
                    .get("errmsg")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                return Err(MobileError::Transport(format!(
                    "Weixin sendmessage failed (ret={ret}): {errmsg}"
                )));
            }
        }
        Ok(())
    }
}

struct WeixinSink {
    api: WeixinApiClient,
    to_user_id: String,
    context_token: Option<String>,
}

#[async_trait]
impl OutboundSink for WeixinSink {
    async fn send_card(&self, card: &MobileCard) -> MobileResult<()> {
        self.api
            .send_text(
                &self.to_user_id,
                self.context_token.as_deref(),
                &card.render_markdown(),
            )
            .await
    }

    async fn send_text(&self, text: &str) -> MobileResult<()> {
        self.api
            .send_text(&self.to_user_id, self.context_token.as_deref(), text)
            .await
    }

    async fn send_file(&self, file_name: &str, _mime_type: &str, data: &[u8]) -> MobileResult<()> {
        self.send_text(&format!("Attachment `{file_name}` ({} bytes)", data.len()))
            .await
    }
}

/// Spawns the background Weixin `iLink` `getupdates` long-poll loop.
pub fn spawn_weixin_connector(
    robot_id: String,
    creds: WeixinCredentials,
    http: reqwest::Client,
    tx: InboundTx,
    status: ConnectorStatusCell,
    cancel: CancellationToken,
) {
    tokio::spawn(async move {
        let api = WeixinApiClient::new(http, &creds);
        let mut cursor = String::new();
        let mut seen = HashSet::<String>::new();
        let mut backoff_secs = 2u64;

        status.set(MobileConnectionState::Connecting, None);
        while !cancel.is_cancelled() {
            let poll_fut = api.post_json(
                "/ilink/bot/getupdates",
                json!({ "get_updates_buf": cursor }),
                45,
            );
            let res = tokio::select! {
                () = cancel.cancelled() => break,
                out = poll_fut => out,
            };
            let data = match res {
                Ok(v) => v,
                Err(err) => {
                    warn!(robot_id = %robot_id, error = %err, "weixin getupdates failed");
                    status.set(MobileConnectionState::Error, Some(err.to_string()));
                    tokio::select! {
                        () = cancel.cancelled() => break,
                        () = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                    }
                    backoff_secs = (backoff_secs * 2).min(60);
                    continue;
                }
            };
            if let Some(ret) = data.get("ret").and_then(Value::as_i64)
                && ret != 0
            {
                let errmsg = data
                    .get("errmsg")
                    .and_then(Value::as_str)
                    .unwrap_or("error");
                status.set(
                    MobileConnectionState::Error,
                    Some(format!("ret={ret}: {errmsg}")),
                );
                tokio::select! {
                    () = cancel.cancelled() => break,
                    () = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                }
                backoff_secs = (backoff_secs * 2).min(60);
                continue;
            }

            backoff_secs = 2;
            status.set(MobileConnectionState::Connected, None);
            if let Some(next_buf) = data.get("get_updates_buf").and_then(Value::as_str)
                && !next_buf.is_empty()
            {
                next_buf.clone_into(&mut cursor);
            }

            if let Some(msgs) = data.get("msgs").and_then(Value::as_array) {
                for msg in msgs {
                    if msg.get("message_type").and_then(Value::as_i64) != Some(1) {
                        continue;
                    }
                    let from_user = msg
                        .get("from_user_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let msg_id = msg
                        .get("message_id")
                        .and_then(Value::as_i64)
                        .map(|n| n.to_string())
                        .or_else(|| {
                            msg.get("client_id")
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                        })
                        .unwrap_or_else(|| Uuid::new_v4().to_string());
                    if from_user.is_empty() || !seen.insert(msg_id.clone()) {
                        continue;
                    }
                    if seen.len() > 2048 {
                        seen.clear();
                    }

                    let context_token = msg
                        .get("context_token")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let mut text_parts = Vec::new();
                    let mut audio_attachments = Vec::new();
                    let mut file_attachments = Vec::new();
                    if let Some(items) = msg.get("item_list").and_then(Value::as_array) {
                        for item in items {
                            if let Some(t) = item
                                .pointer("/text_item/text")
                                .and_then(Value::as_str)
                                .filter(|s| !s.trim().is_empty())
                            {
                                text_parts.push(t.trim().to_owned());
                            } else if let Some(voice) = item.get("voice_item") {
                                if let Some(voice_txt) = voice
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.trim().is_empty())
                                {
                                    text_parts.push(voice_txt.trim().to_owned());
                                } else if let Some(bytes) =
                                    download_weixin_media(&api.http, voice, None).await
                                {
                                    audio_attachments.push(InboundAudio {
                                        data: bytes,
                                        mime_type: "audio/ogg".to_owned(),
                                        file_name: format!("voice-{msg_id}.ogg"),
                                    });
                                }
                            } else if let Some(img) = item.get("image_item") {
                                let aes_override = img.get("aeskey").and_then(Value::as_str);
                                if let Some(bytes) =
                                    download_weixin_media(&api.http, img, aes_override).await
                                {
                                    file_attachments.push(InboundFile {
                                        data: bytes,
                                        mime_type: "image/jpeg".to_owned(),
                                        file_name: format!("image-{msg_id}.jpg"),
                                    });
                                }
                            } else if let Some(file_item) = item.get("file_item") {
                                let fname = file_item
                                    .get("file_name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("weixin-file.bin")
                                    .to_owned();
                                if let Some(bytes) =
                                    download_weixin_media(&api.http, file_item, None).await
                                {
                                    let mime =
                                        guess_mime_from_name(&fname, "application/octet-stream");
                                    file_attachments.push(InboundFile {
                                        data: bytes,
                                        mime_type: mime,
                                        file_name: fname,
                                    });
                                }
                            } else if let Some(video) = item.get("video_item")
                                && let Some(bytes) =
                                    download_weixin_media(&api.http, video, None).await
                            {
                                file_attachments.push(InboundFile {
                                    data: bytes,
                                    mime_type: "video/mp4".to_owned(),
                                    file_name: format!("video-{msg_id}.mp4"),
                                });
                            }
                        }
                    }
                    let text = text_parts.join("\n");
                    if text.is_empty()
                        && audio_attachments.is_empty()
                        && file_attachments.is_empty()
                    {
                        continue;
                    }

                    let sink: Arc<dyn OutboundSink> = Arc::new(WeixinSink {
                        api: api.clone(),
                        to_user_id: from_user.clone(),
                        context_token,
                    });
                    let _ = tx
                        .send(InboundMessage {
                            robot_id: robot_id.clone(),
                            platform: MobilePlatformType::Weixin,
                            session_key: format!("weixin:{robot_id}:{from_user}"),
                            message_id: msg_id,
                            user_id: from_user.clone(),
                            user_name: from_user.clone(),
                            chat_id: from_user,
                            text,
                            audio_attachments,
                            file_attachments,
                            sink,
                        })
                        .await;
                }
            }
        }
        status.set(MobileConnectionState::Stopped, None);
    });
}

async fn download_weixin_media(
    http: &reqwest::Client,
    item: &Value,
    aes_key_override: Option<&str>,
) -> Option<Vec<u8>> {
    let media = item.get("media").unwrap_or(item);
    let url = media
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| s.starts_with("http"))
        .map(ToOwned::to_owned)
        .or_else(|| {
            let param = media
                .get("encrypt_query_param")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())?;
            let encoded: String = url::form_urlencoded::byte_serialize(param.as_bytes()).collect();
            Some(format!(
                "https://novac2c.cdn.weixin.qq.com/c2c/download?encrypted_query_param={encoded}"
            ))
        })?;
    let resp = http
        .get(&url)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let raw = resp.bytes().await.ok()?.to_vec();
    if raw.is_empty() || raw.len() > 25 * 1024 * 1024 {
        return None;
    }
    let raw_key = aes_key_override
        .or_else(|| media.get("aes_key").and_then(Value::as_str))
        .or_else(|| item.get("aes_key").and_then(Value::as_str));
    if let Some(key) = raw_key.and_then(parse_weixin_aes_key)
        && let Some(decrypted) = decrypt_aes_128_ecb(&raw, &key)
    {
        return Some(decrypted);
    }
    Some(raw)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_weixin_aes_128_ecb_and_key_parsing() {
        let hex_key = "00112233445566778899aabbccddeeff";
        let key = parse_weixin_aes_key(hex_key).unwrap();
        let b64_key = BASE64.encode(key);
        assert_eq!(parse_weixin_aes_key(&b64_key), Some(key));
        let wrapped = BASE64.encode(hex_key.as_bytes());
        assert_eq!(parse_weixin_aes_key(&wrapped), Some(key));

        let plain = b"hello pigu weixin cdn payload!";
        let enc = encrypt_aes_128_ecb(plain, &key);
        let dec = decrypt_aes_128_ecb(&enc, &key).unwrap();
        assert_eq!(dec, plain);
    }
}
