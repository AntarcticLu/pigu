//! Incremental Server-Sent Events (SSE) parser and stream timeout utilities shared by all 4 cloud
//! streaming protocols.

use std::time::Duration;

use futures_util::{Stream, StreamExt};
use tokio_util::sync::CancellationToken;

use crate::error::{ProviderError, ProviderResult};

/// Default per-chunk SSE read idle timeout (3 minutes).
pub const DEFAULT_STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(180);

/// Returns the active SSE stream idle timeout, honoring optional `PIGU_STREAM_IDLE_TIMEOUT_SECS`
/// clamped between 10s and 900s.
#[must_use]
pub fn stream_idle_timeout() -> Duration {
    std::env::var("PIGU_STREAM_IDLE_TIMEOUT_SECS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .map_or(DEFAULT_STREAM_IDLE_TIMEOUT, |secs| {
            Duration::from_secs(secs.clamp(10, 900))
        })
}

/// Reads the next chunk from an HTTP byte stream with cancellation and per-chunk idle timeout.
pub(crate) async fn next_stream_chunk<S, T>(
    byte_stream: &mut S,
    cancel: &CancellationToken,
    provider_id: &str,
    idle_timeout: Duration,
) -> ProviderResult<Option<T>>
where
    S: Stream<Item = Result<T, reqwest::Error>> + Unpin,
{
    tokio::select! {
        () = cancel.cancelled() => Err(ProviderError::Cancelled),
        res = tokio::time::timeout(idle_timeout, byte_stream.next()) => match res {
            Ok(Some(Ok(chunk))) => Ok(Some(chunk)),
            Ok(Some(Err(err))) => Err(ProviderError::Transport(err)),
            Ok(None) => Ok(None),
            Err(_) => Err(ProviderError::StreamIdleTimeout {
                provider_id: provider_id.to_owned(),
                timeout_secs: idle_timeout.as_secs().max(1),
            }),
        },
    }
}

/// Parses optional upstream `retry-after-ms` or `retry-after` (seconds) HTTP headers.
pub(crate) fn parse_retry_after_ms(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    if let Some(ms) = headers
        .get("retry-after-ms")
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.trim().parse::<u64>().ok())
    {
        return Some(ms);
    }
    let raw = headers.get("retry-after")?.to_str().ok()?.trim();
    raw.parse::<u64>()
        .ok()
        .map(|secs| secs.saturating_mul(1000))
}

/// Parses optional upstream `x-should-retry` (`true` / `false`) HTTP header.
pub(crate) fn parse_should_retry(headers: &reqwest::header::HeaderMap) -> Option<bool> {
    let raw = headers.get("x-should-retry")?.to_str().ok()?.trim();
    if raw.eq_ignore_ascii_case("true") {
        return Some(true);
    }
    if raw.eq_ignore_ascii_case("false") {
        return Some(false);
    }
    None
}

/// One decoded SSE event frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseFrame {
    /// Optional `event:` field value.
    pub event: Option<String>,
    /// Joined `data:` lines.
    pub data: String,
}

/// Stateful incremental SSE byte-stream parser handling arbitrary TCP chunk splits,
/// multi-byte UTF-8 boundaries, and `\r\n` / `\n`.
#[derive(Debug, Default)]
pub struct SseParser {
    pending_bytes: Vec<u8>,
    buffer: String,
    current_event: Option<String>,
    data_lines: Vec<String>,
}

impl SseParser {
    /// Creates an empty parser.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends UTF-8 bytes from the network stream and returns all complete [`SseFrame`]s decoded so far.
    ///
    /// Buffers incomplete trailing multi-byte UTF-8 sequences across TCP chunk boundaries so
    /// CJK characters and emoji are never corrupted into `U+FFFD`.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseFrame> {
        self.pending_bytes.extend_from_slice(chunk);
        self.decode_valid_utf8_prefix();
        self.drain_complete_lines()
    }

    /// Flushes any trailing buffered frame when the underlying HTTP body reaches EOF.
    pub fn finish(&mut self) -> Vec<SseFrame> {
        if !self.pending_bytes.is_empty() {
            let lossy = String::from_utf8_lossy(&self.pending_bytes);
            self.buffer.push_str(&lossy);
            self.pending_bytes.clear();
        }
        let mut frames = self.drain_complete_lines();
        if !self.buffer.is_empty() {
            let line = std::mem::take(&mut self.buffer);
            let trimmed = line.trim_end_matches('\r');
            if let Some(frame) = self.process_line(trimmed) {
                frames.push(frame);
            }
        }
        if let Some(frame) = self.flush_frame() {
            frames.push(frame);
        }
        frames
    }

    fn decode_valid_utf8_prefix(&mut self) {
        while !self.pending_bytes.is_empty() {
            match std::str::from_utf8(&self.pending_bytes) {
                Ok(valid) => {
                    self.buffer.push_str(valid);
                    self.pending_bytes.clear();
                    break;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        if let Ok(valid) = std::str::from_utf8(&self.pending_bytes[..valid_up_to]) {
                            self.buffer.push_str(valid);
                        }
                        self.pending_bytes.drain(..valid_up_to);
                    }
                    if let Some(bad_len) = err.error_len() {
                        // Permanently invalid byte sequence: replace and advance.
                        self.buffer.push('\u{FFFD}');
                        self.pending_bytes
                            .drain(..bad_len.min(self.pending_bytes.len()));
                    } else {
                        // Incomplete multi-byte sequence at end of chunk: wait for next bytes.
                        break;
                    }
                }
            }
        }
    }

    fn drain_complete_lines(&mut self) -> Vec<SseFrame> {
        let mut frames = Vec::new();
        while let Some(pos) = self.buffer.find('\n') {
            let mut line = self.buffer[..pos].to_owned();
            self.buffer.drain(..=pos);
            if line.ends_with('\r') {
                line.pop();
            }
            if let Some(frame) = self.process_line(&line) {
                frames.push(frame);
            }
        }
        frames
    }

    fn process_line(&mut self, line: &str) -> Option<SseFrame> {
        if line.is_empty() {
            return self.flush_frame();
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = match line.split_once(':') {
            Some((k, v)) => (k, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "event" => {
                self.current_event = Some(value.to_owned());
            }
            "data" => {
                self.data_lines.push(value.to_owned());
            }
            _ => {}
        }
        None
    }

    fn flush_frame(&mut self) -> Option<SseFrame> {
        if self.data_lines.is_empty() {
            self.current_event = None;
            return None;
        }
        let data = self.data_lines.join("\n");
        self.data_lines.clear();
        let event = self.current_event.take();
        Some(SseFrame { event, data })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_split_chunks_and_crlf_frames() {
        let mut parser = SseParser::new();
        assert_eq!(parser.push(b"event: content_block_delta\r\nda").len(), 0);
        let frames = parser.push(b"ta: {\"text\":\"hi\"}\r\n\r\ndata: [DONE]\n\n");
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].event.as_deref(), Some("content_block_delta"));
        assert_eq!(frames[0].data, "{\"text\":\"hi\"}");
        assert_eq!(frames[1].event, None);
        assert_eq!(frames[1].data, "[DONE]");
    }

    #[tokio::test]
    async fn next_stream_chunk_aborts_with_idle_timeout_when_stream_stalls() {
        let mut stalled = futures_util::stream::pending::<Result<Vec<u8>, reqwest::Error>>();
        let cancel = CancellationToken::new();
        let res =
            next_stream_chunk(&mut stalled, &cancel, "deepseek", Duration::from_millis(30)).await;
        assert!(matches!(
            res,
            Err(ProviderError::StreamIdleTimeout { ref provider_id, .. }) if provider_id == "deepseek"
        ));
    }

    #[test]
    fn parses_retry_after_and_should_retry_headers() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "retry-after-ms",
            reqwest::header::HeaderValue::from_static("1750"),
        );
        headers.insert(
            "x-should-retry",
            reqwest::header::HeaderValue::from_static("false"),
        );
        assert_eq!(parse_retry_after_ms(&headers), Some(1750));
        assert_eq!(parse_should_retry(&headers), Some(false));
    }
}
