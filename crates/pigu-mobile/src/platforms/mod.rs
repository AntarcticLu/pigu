//! Native Rust long-connection IM platform connectors (Feishu/Lark, Weixin `iLink`, `DingTalk` Stream, `WeCom` AI Bot, `QQBot`).

pub mod dingtalk;
pub mod feishu;
pub mod qqbot;
pub mod wecom;
pub mod weixin;

use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use pigu_schema::mobile::{MobileConnectionState, MobilePlatformType, MobileRobotStatus};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::error::MobileResult;

/// Structured interactive card emitted by Pigu mobile handlers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MobileCard {
    /// Card header title.
    pub title: String,
    /// Card body in Markdown.
    pub markdown: String,
    /// Optional header accent (`blue`, `green`, `orange`, `red`, `grey`).
    pub color: Option<String>,
}

impl MobileCard {
    /// Creates a standard card with title and markdown body.
    #[must_use]
    pub fn new(title: impl Into<String>, markdown: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            markdown: markdown.into(),
            color: Some("blue".to_owned()),
        }
    }

    /// Renders a clean plain-Markdown fallback for platforms without interactive cards.
    #[must_use]
    pub fn render_markdown(&self) -> String {
        if self.title.trim().is_empty() {
            return self.markdown.clone();
        }
        if self.markdown.trim().is_empty() {
            return format!("**{}**", self.title.trim());
        }
        format!("**{}**\n\n{}", self.title.trim(), self.markdown)
    }
}

/// Inbound audio attachment (voice note) captured from an IM platform.
#[derive(Debug, Clone)]
pub struct InboundAudio {
    /// Raw audio bytes.
    pub data: Vec<u8>,
    /// MIME type (`audio/ogg`, `audio/wav`, `audio/amr`, etc.).
    pub mime_type: String,
    /// Filename hint.
    pub file_name: String,
}

/// Inbound file/image attachment captured from an IM platform.
#[derive(Debug, Clone)]
pub struct InboundFile {
    /// Raw file bytes.
    pub data: Vec<u8>,
    /// MIME type.
    pub mime_type: String,
    /// Filename.
    pub file_name: String,
}

/// Outbound reply sink passed alongside each [`InboundMessage`] so handlers and simulators
/// share the exact same reply code path.
#[async_trait]
pub trait OutboundSink: Send + Sync {
    /// Sends a structured card (native Feishu card or Markdown fallback on other platforms).
    async fn send_card(&self, card: &MobileCard) -> MobileResult<()>;

    /// Sends a plain text or markdown message.
    async fn send_text(&self, text: &str) -> MobileResult<()>;

    /// Sends a transient progress/streaming update (default: no-op).
    async fn send_progress(&self, _text: &str) -> MobileResult<()> {
        Ok(())
    }

    /// Sends a local file attachment back to the IM user.
    async fn send_file(&self, file_name: &str, mime_type: &str, data: &[u8]) -> MobileResult<()>;
}

/// Normalized inbound event emitted by any of the 5 IM connectors (or `simulate`).
pub struct InboundMessage {
    /// Pigu robot ID.
    pub robot_id: String,
    /// Source IM platform.
    pub platform: MobilePlatformType,
    /// Stable per-chat session routing key (`<platform>:<robotId>:<chatId>`).
    pub session_key: String,
    /// Platform message ID for deduplication/reply threading.
    pub message_id: String,
    /// Sender platform user ID.
    pub user_id: String,
    /// Sender display name.
    pub user_name: String,
    /// Chat / DM / group ID.
    pub chat_id: String,
    /// Message text body.
    pub text: String,
    /// Optional audio voice notes.
    pub audio_attachments: Vec<InboundAudio>,
    /// Optional file/image attachments.
    pub file_attachments: Vec<InboundFile>,
    /// Outbound reply sink bound to this inbound message's conversation context.
    pub sink: Arc<dyn OutboundSink>,
}

/// Shared status cell updated by each running platform connector task.
#[derive(Clone)]
pub struct ConnectorStatusCell {
    inner: Arc<RwLock<MobileRobotStatus>>,
}

impl Default for ConnectorStatusCell {
    fn default() -> Self {
        Self::new()
    }
}

impl ConnectorStatusCell {
    /// Creates a new status cell initialized to `Stopped`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(MobileRobotStatus {
                state: MobileConnectionState::Stopped,
                error: None,
            })),
        }
    }

    /// Reads the current snapshot.
    #[must_use]
    pub fn get(&self) -> MobileRobotStatus {
        self.inner.read().map_or(
            MobileRobotStatus {
                state: MobileConnectionState::Stopped,
                error: None,
            },
            |g| g.clone(),
        )
    }

    /// Updates state and optional error message.
    pub fn set(&self, state: MobileConnectionState, error: Option<String>) {
        if let Ok(mut guard) = self.inner.write() {
            guard.state = state;
            guard.error = error;
        }
    }
}

/// Handle to one live background connector task.
pub struct RunningConnector {
    /// Cancellation token stopping the background loop cleanly.
    pub cancel: CancellationToken,
    /// Live status cell.
    pub status: ConnectorStatusCell,
}

impl RunningConnector {
    /// Stops the connector and marks status `Stopped`.
    pub fn stop(&self) {
        self.cancel.cancel();
        self.status.set(MobileConnectionState::Stopped, None);
    }
}

/// Bounded sender used by connectors to deliver inbound messages into `MobileManager`.
pub type InboundTx = mpsc::Sender<InboundMessage>;

/// Splits long UTF-8 text into chunks of at most `max_chars` characters, preferring newline boundaries.
#[must_use]
pub fn split_text_chunks(text: &str, max_chars: usize) -> Vec<String> {
    let limit = max_chars.max(64);
    if text.chars().count() <= limit {
        return vec![text.to_owned()];
    }
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;

    for line in text.split_inclusive('\n') {
        let line_len = line.chars().count();
        if current_len + line_len <= limit {
            current.push_str(line);
            current_len += line_len;
            continue;
        }
        if !current.is_empty() {
            chunks.push(std::mem::take(&mut current));
            current_len = 0;
        }
        if line_len <= limit {
            current.push_str(line);
            current_len = line_len;
        } else {
            let mut buf = String::new();
            let mut count = 0usize;
            for ch in line.chars() {
                buf.push(ch);
                count += 1;
                if count >= limit {
                    chunks.push(std::mem::take(&mut buf));
                    count = 0;
                }
            }
            if !buf.is_empty() {
                current = buf;
                current_len = count;
            }
        }
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// Builds a `multipart/form-data` payload with text fields and one binary file part.
#[must_use]
pub(crate) fn build_multipart_body(
    boundary: &str,
    fields: &[(&str, &str)],
    file_field: &str,
    file_name: &str,
    mime_type: &str,
    data: &[u8],
) -> Vec<u8> {
    let mut body = Vec::with_capacity(data.len() + 512);
    for (k, v) in fields {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n").as_bytes(),
        );
    }
    let safe_name = file_name.replace(['"', '\r', '\n'], "_");
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"{file_field}\"; filename=\"{safe_name}\"\r\nContent-Type: {mime_type}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

/// Decrypts an AES-256-CBC payload with PKCS#7 padding (supporting both 16-byte and 32-byte blocks).
#[must_use]
pub(crate) fn decrypt_aes_256_cbc(
    ciphertext: &[u8],
    key: &[u8; 32],
    iv: &[u8; 16],
) -> Option<Vec<u8>> {
    use aes::Aes256;
    use aes::cipher::generic_array::GenericArray;
    use aes::cipher::{BlockDecrypt as _, KeyInit as _};

    if ciphertext.is_empty() || ciphertext.len() % 16 != 0 {
        return None;
    }
    let cipher = Aes256::new(GenericArray::from_slice(key));
    let mut out = Vec::with_capacity(ciphertext.len());
    let mut prev = *iv;
    for chunk in ciphertext.chunks_exact(16) {
        let mut block_arr = [0u8; 16];
        block_arr.copy_from_slice(chunk);
        let block = GenericArray::from_mut_slice(&mut block_arr);
        cipher.decrypt_block(block);
        for (b, p) in block_arr.iter_mut().zip(prev.iter()) {
            *b ^= *p;
        }
        out.extend_from_slice(&block_arr);
        prev.copy_from_slice(chunk);
    }
    let pad = usize::from(*out.last()?);
    if pad == 0 || pad > 32 || pad > out.len() {
        return Some(out);
    }
    let split = out.len() - pad;
    let expected = u8::try_from(pad).ok()?;
    if out[split..].iter().all(|&b| b == expected) {
        out.truncate(split);
    }
    Some(out)
}

/// Infers a MIME type from a filename extension, falling back to `fallback`.
#[must_use]
pub(crate) fn guess_mime_from_name(file_name: &str, fallback: &str) -> String {
    let ext = std::path::Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "pdf" => "application/pdf",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" | "opus" => "audio/ogg",
        "m4a" => "audio/mp4",
        "mp4" => "video/mp4",
        "txt" | "md" | "log" | "rs" | "ts" | "tsx" | "js" | "py" | "json" | "toml" | "yaml"
        | "yml" => "text/plain",
        _ => fallback,
    }
    .to_owned()
}
