//! Typed errors for cloud HTTP providers and native CLI agent subprocesses.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pigu_schema::session::SessionError;

/// Result alias for `pigu-providers`.
pub type ProviderResult<T> = Result<T, ProviderError>;

/// Errors raised while configuring, routing, or streaming from a provider.
#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    /// Unknown provider ID.
    #[error("provider not found: {0}")]
    ProviderNotFound(String),
    /// Unknown or unsupported model reference.
    #[error("model not found: {provider_id}/{model_id}")]
    ModelNotFound {
        /// Provider ID.
        provider_id: String,
        /// Model ID.
        model_id: String,
    },
    /// Missing API key or endpoint configuration.
    #[error("provider {provider_id} is not configured: {reason}")]
    NotConfigured {
        /// Provider ID.
        provider_id: String,
        /// Human-readable reason.
        reason: String,
    },
    /// Upstream HTTP status failure.
    #[error("upstream HTTP {status} from {provider_id}: {body}")]
    HttpStatus {
        /// Provider ID.
        provider_id: String,
        /// HTTP status code.
        status: u16,
        /// Response body snippet.
        body: String,
        /// Optional retry-after hint (ms).
        retry_after_ms: Option<u64>,
        /// Optional explicit upstream `x-should-retry` directive.
        should_retry: Option<bool>,
    },
    /// Upstream SSE stream produced no bytes within the configured idle timeout.
    #[error("stream idle timeout after {timeout_secs}s from {provider_id}")]
    StreamIdleTimeout {
        /// Provider ID.
        provider_id: String,
        /// Idle duration before aborting the stalled stream (seconds).
        timeout_secs: u64,
    },
    /// Network / transport error.
    #[error("network error: {0}")]
    Transport(#[from] reqwest::Error),
    /// Stream / JSON parsing error.
    #[error("protocol parse error: {0}")]
    Parse(String),
    /// Native CLI binary missing or failed to execute.
    #[error("native CLI `{engine}` failed: {message}")]
    NativeCli {
        /// Engine slug.
        engine: String,
        /// Failure detail.
        message: String,
    },
    /// Request was cancelled by user or shutdown.
    #[error("provider request cancelled")]
    Cancelled,
    /// Filesystem IO error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

impl ProviderError {
    /// Returns `true` when this error is a transient transport/socket disconnect, stream stall,
    /// rate-limit, or upstream 5xx gateway error safe to retry.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Transport(_) | Self::StreamIdleTimeout { .. } => true,
            Self::HttpStatus {
                status,
                body,
                should_retry,
                ..
            } => {
                if let Some(directive) = should_retry {
                    return *directive;
                }
                if *status == 429 && is_non_retryable_billing_limit(body) {
                    return false;
                }
                if *status == 503 && is_non_retryable_model_unavailable(body) {
                    return false;
                }
                *status == 408 || *status == 429 || (500..=599).contains(status)
            }
            Self::Parse(msg) => {
                let lower = msg.to_ascii_lowercase();
                lower.contains("econnreset")
                    || lower.contains("connection reset")
                    || lower.contains("broken pipe")
                    || lower.contains("unexpected eof")
                    || lower.contains("closed unexpectedly")
                    || lower.contains("stream disconnected")
            }
            _ => false,
        }
    }

    /// Returns `true` when the failure already burned a long timeout window so retries should be
    /// capped tighter than fast socket resets.
    #[must_use]
    pub fn is_timeout_like(&self) -> bool {
        match self {
            Self::StreamIdleTimeout { .. } => true,
            Self::Transport(err) => err.is_timeout(),
            Self::HttpStatus { status, .. } => matches!(status, 408 | 504 | 524),
            _ => false,
        }
    }

    /// Computes a jittered exponential backoff delay for retry attempt `attempt` (0-indexed),
    /// respecting any upstream `Retry-After` / `retry-after-ms` hint bounded to 60 seconds.
    #[must_use]
    pub fn retry_delay(&self, attempt: u32) -> Duration {
        let base_ms: u64 = match attempt {
            0 => 500,
            1 => 1_200,
            2 => 2_500,
            3 => 5_000,
            _ => 10_000,
        };
        let jittered_ms = apply_jitter_ms(base_ms, attempt);
        if let Self::HttpStatus {
            retry_after_ms: Some(ms),
            ..
        } = self
        {
            let hinted_ms = (*ms).clamp(200, 60_000);
            return Duration::from_millis(jittered_ms.max(hinted_ms));
        }
        Duration::from_millis(jittered_ms)
    }

    /// Converts this provider error into a wire-compatible [`SessionError`].
    #[must_use]
    pub fn to_session_error(&self) -> SessionError {
        match self {
            Self::HttpStatus {
                status,
                body,
                retry_after_ms,
                ..
            } => SessionError {
                error_type: "provider_http_error".to_owned(),
                message: format!("HTTP {status}: {body}"),
                status: Some(*status),
                response: None,
                retry_after_ms: *retry_after_ms,
            },
            Self::StreamIdleTimeout { .. } => SessionError {
                error_type: "stream_idle_timeout".to_owned(),
                message: self.to_string(),
                status: None,
                response: None,
                retry_after_ms: None,
            },
            Self::Cancelled => SessionError {
                error_type: "interrupted".to_owned(),
                message: self.to_string(),
                status: None,
                response: None,
                retry_after_ms: None,
            },
            Self::NotConfigured { .. } => SessionError {
                error_type: "provider_not_configured".to_owned(),
                message: self.to_string(),
                status: None,
                response: None,
                retry_after_ms: None,
            },
            Self::NativeCli { .. } => SessionError {
                error_type: "native_cli_error".to_owned(),
                message: self.to_string(),
                status: None,
                response: None,
                retry_after_ms: None,
            },
            _ => SessionError {
                error_type: "provider_error".to_owned(),
                message: self.to_string(),
                status: None,
                response: None,
                retry_after_ms: None,
            },
        }
    }
}

fn is_non_retryable_billing_limit(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("enforced_spend_limit_reached")
        || lower.contains("insufficient_quota")
        || lower.contains("billing_hard_limit_reached")
        || lower.contains("credit balance is too low")
        || lower.contains("account is out of credits")
}

fn is_non_retryable_model_unavailable(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("model_not_found")
        || lower.contains("no available channel")
        || body.contains("无可用渠道")
}

fn apply_jitter_ms(base_ms: u64, attempt: u32) -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::from(d.subsec_nanos()));
    let mixed = nanos ^ (u64::from(attempt).wrapping_mul(0x9E37_79B9));
    // Spread delay evenly within [80%, 120%] of base_ms without extra PRNG dependencies.
    let pct = 80 + (mixed % 41);
    base_ms.saturating_mul(pct) / 100
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn honors_should_retry_header_and_blocks_billing_hard_caps() {
        let hard_cap = ProviderError::HttpStatus {
            provider_id: "anthropic".to_owned(),
            status: 429,
            body: r#"{"error":{"details":{"error_code":"enforced_spend_limit_reached"}}}"#
                .to_owned(),
            retry_after_ms: None,
            should_retry: None,
        };
        assert!(!hard_cap.is_transient());

        let normal_rate_limit = ProviderError::HttpStatus {
            provider_id: "anthropic".to_owned(),
            status: 429,
            body: "rate limit exceeded, slow down".to_owned(),
            retry_after_ms: Some(4_500),
            should_retry: None,
        };
        assert!(normal_rate_limit.is_transient());
        assert!(normal_rate_limit.retry_delay(0) >= Duration::from_millis(4_500));

        let explicit_no = ProviderError::HttpStatus {
            provider_id: "openai".to_owned(),
            status: 503,
            body: "maintenance".to_owned(),
            retry_after_ms: None,
            should_retry: Some(false),
        };
        assert!(!explicit_no.is_transient());

        let explicit_yes = ProviderError::HttpStatus {
            provider_id: "custom".to_owned(),
            status: 400,
            body: "transient".to_owned(),
            retry_after_ms: None,
            should_retry: Some(true),
        };
        assert!(explicit_yes.is_transient());

        let idle_err = ProviderError::StreamIdleTimeout {
            provider_id: "deepseek".to_owned(),
            timeout_secs: 180,
        };
        assert!(idle_err.is_transient());
        assert!(idle_err.is_timeout_like());
    }

    #[test]
    fn jittered_backoff_stays_within_expected_bounds() {
        let err = ProviderError::Parse("ECONNRESET".to_owned());
        let d0 = err.retry_delay(0).as_millis();
        let d4 = err.retry_delay(4).as_millis();
        assert!((400..=600).contains(&d0), "d0={d0}");
        assert!((8_000..=12_000).contains(&d4), "d4={d4}");
    }
}
