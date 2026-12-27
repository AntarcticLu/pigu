//! Cross-platform OS HTTP proxy detection (macOS `scutil --proxy`, Windows Registry
//! `Internet Settings`, and standard proxy environment variables) for pure-Rust LLM clients
//! and native CLI subprocesses launched from desktop GUI environments.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const PROXY_CACHE_TTL: Duration = Duration::from_secs(15);

#[derive(Debug, Clone)]
struct CachedProxy {
    value: Option<String>,
    checked_at: Instant,
}

static OS_PROXY_CACHE: OnceLock<Mutex<Option<CachedProxy>>> = OnceLock::new();

/// Returns `true` when any standard HTTP/HTTPS/ALL proxy environment variable is explicitly set.
#[must_use]
pub fn has_explicit_proxy_env() -> bool {
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ] {
        if let Ok(val) = std::env::var(key)
            && !val.trim().is_empty()
        {
            return true;
        }
    }
    false
}

/// Detects an active HTTP/HTTPS proxy URL from environment variables or OS system proxy settings.
///
/// Results from OS queries (`scutil --proxy` / Windows Registry) are cached for 15 seconds so
/// toggling Clash / Surge / `V2Ray` / corporate proxies takes effect automatically without restarts.
#[must_use]
pub fn detect_system_http_proxy() -> Option<String> {
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                return Some(trimmed.to_owned());
            }
        }
    }

    let cell = OS_PROXY_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cell.lock()
        && let Some(cached) = guard.as_ref()
        && cached.checked_at.elapsed() < PROXY_CACHE_TTL
    {
        return cached.value.clone();
    }

    let detected = query_os_http_proxy();
    if let Ok(mut guard) = cell.lock() {
        *guard = Some(CachedProxy {
            value: detected.clone(),
            checked_at: Instant::now(),
        });
    }
    detected
}

fn query_os_http_proxy() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("/usr/sbin/scutil")
            .arg("--proxy")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        parse_mac_scutil_proxy(&text)
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("reg.exe");
        cmd.args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings",
        ])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x0800_0000);
        let output = cmd.output().ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        parse_windows_reg_proxy(&text)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        None
    }
}

/// Parses `scutil --proxy` stdout on macOS into an `http://host:port` proxy URL.
#[must_use]
pub fn parse_mac_scutil_proxy(text: &str) -> Option<String> {
    let field = |name: &str| -> Option<String> {
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix(name) {
                let rest = rest.trim_start();
                if let Some(val) = rest.strip_prefix(':') {
                    let clean = val.trim();
                    if !clean.is_empty() {
                        return Some(clean.to_owned());
                    }
                }
            }
        }
        None
    };

    if field("HTTPSEnable").as_deref() == Some("1")
        && let (Some(host), Some(port)) = (field("HTTPSProxy"), field("HTTPSPort"))
    {
        return Some(format!("http://{host}:{port}"));
    }
    if field("HTTPEnable").as_deref() == Some("1")
        && let (Some(host), Some(port)) = (field("HTTPProxy"), field("HTTPPort"))
    {
        return Some(format!("http://{host}:{port}"));
    }
    None
}

/// Parses Windows `reg query ...\Internet Settings` output into an `http://host:port` proxy URL.
#[must_use]
pub fn parse_windows_reg_proxy(text: &str) -> Option<String> {
    let mut enabled = false;
    let mut server = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() >= 3 {
            if parts[0].eq_ignore_ascii_case("ProxyEnable") {
                enabled = parts[2].eq_ignore_ascii_case("0x1") || parts[2] == "1";
            } else if parts[0].eq_ignore_ascii_case("ProxyServer") {
                server = parts[2..].join(" ");
            }
        }
    }
    if !enabled || server.trim().is_empty() {
        return None;
    }
    let clean = server.trim();
    if clean.contains('=') {
        for prefix in ["https=", "http="] {
            for seg in clean.split(';') {
                let s = seg.trim();
                if let Some(val) = s
                    .get(..prefix.len())
                    .filter(|p| p.eq_ignore_ascii_case(prefix))
                    .and_then(|_| s.get(prefix.len()..))
                {
                    let addr = val.trim();
                    if !addr.is_empty() {
                        return Some(ensure_http_scheme(addr));
                    }
                }
            }
        }
        return None;
    }
    Some(ensure_http_scheme(clean))
}

fn ensure_http_scheme(addr: &str) -> String {
    if addr.starts_with("http://") || addr.starts_with("https://") {
        addr.to_owned()
    } else {
        format!("http://{addr}")
    }
}

/// Returns `true` when `host` is a loopback address or matches `NO_PROXY` / `no_proxy`.
#[must_use]
pub fn is_loopback_or_no_proxy(host: &str) -> bool {
    let lower = host.trim().trim_matches(['[', ']']).to_ascii_lowercase();
    if lower.is_empty()
        || matches!(
            lower.as_str(),
            "localhost" | "127.0.0.1" | "::1" | "0.0.0.0"
        )
        || lower.ends_with(".localhost")
        || lower.starts_with("127.")
    {
        return true;
    }
    let no_proxy = std::env::var("NO_PROXY")
        .or_else(|_| std::env::var("no_proxy"))
        .unwrap_or_default();
    for entry in no_proxy.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if entry == "*" {
            return true;
        }
        let rule = entry.trim_start_matches('.').to_ascii_lowercase();
        let rule_host = rule.split(':').next().unwrap_or(&rule);
        if lower == rule_host || lower.ends_with(&format!(".{rule_host}")) {
            return true;
        }
    }
    false
}

/// Builds an LLM-tuned `reqwest::Client` that dynamically respects env and OS system HTTP proxies
/// while bypassing loopback addresses and `NO_PROXY` entries.
#[must_use]
pub fn build_proxy_aware_llm_client() -> reqwest::Client {
    let dynamic_proxy = reqwest::Proxy::custom(|url| {
        if let Some(host) = url.host_str()
            && is_loopback_or_no_proxy(host)
        {
            return None;
        }
        detect_system_http_proxy()
    });
    reqwest::Client::builder()
        .proxy(dynamic_proxy)
        .connect_timeout(Duration::from_secs(20))
        .pool_idle_timeout(Duration::from_secs(15))
        .pool_max_idle_per_host(4)
        .tcp_keepalive(Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// Builds a direct (no-proxy) `reqwest::Client` for resilient fallback when an OS proxy is unreachable.
#[must_use]
pub fn build_direct_llm_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(12))
        .pool_idle_timeout(Duration::from_secs(15))
        .pool_max_idle_per_host(4)
        .tcp_keepalive(Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_macos_scutil_proxy_https_and_http() {
        let scutil = r"
<dictionary> {
  HTTPEnable : 1
  HTTPPort : 7890
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 1
  HTTPSPort : 7891
  HTTPSProxy : 127.0.0.1
}
";
        assert_eq!(
            parse_mac_scutil_proxy(scutil).as_deref(),
            Some("http://127.0.0.1:7891")
        );

        let disabled = r"
<dictionary> {
  HTTPEnable : 0
  HTTPSEnable : 0
}
";
        assert_eq!(parse_mac_scutil_proxy(disabled), None);
    }

    #[test]
    fn parses_windows_registry_proxy_single_and_scheme_map() {
        let reg_single = r"
    ProxyEnable    REG_DWORD    0x1
    ProxyServer    REG_SZ    127.0.0.1:7890
";
        assert_eq!(
            parse_windows_reg_proxy(reg_single).as_deref(),
            Some("http://127.0.0.1:7890")
        );

        let reg_multi = r"
    ProxyEnable    REG_DWORD    0x1
    ProxyServer    REG_SZ    http=127.0.0.1:8080;https=127.0.0.1:8443
";
        assert_eq!(
            parse_windows_reg_proxy(reg_multi).as_deref(),
            Some("http://127.0.0.1:8443")
        );
    }

    #[test]
    fn detects_loopback_hosts_cleanly() {
        assert!(is_loopback_or_no_proxy("127.0.0.1"));
        assert!(is_loopback_or_no_proxy("localhost"));
        assert!(is_loopback_or_no_proxy("::1"));
        assert!(!is_loopback_or_no_proxy("api.openai.com"));
    }
}
