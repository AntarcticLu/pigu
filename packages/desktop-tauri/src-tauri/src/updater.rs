//! Desktop self-update version probing against GitHub Releases.
//!
//! Mirrors `packages/desktop/src/main/service/self-update-probe.ts` so the Settings -> Models
//! local device card shows accurate version status (`up-to-date`, `available`, or `offline`)
//! instead of spinning indefinitely on `idle`.

use std::cmp::Ordering;
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use serde::Serialize;
use serde_json::json;
use tauri::{AppHandle, Emitter};
use tauri_plugin_opener::OpenerExt;
use tokio::sync::Mutex as AsyncMutex;
use tracing::{debug, info, warn};

const REPO_BASE: &str = "https://github.com/AntarcticLu/pigu";
const PROBE_TIMEOUT: Duration = Duration::from_secs(8);

/// Serialized self-update status matching `SelfUpdateStateSchema` in `ipc-rpc/app.ts`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SelfUpdateState {
    /// One of `idle | checking | offline | up-to-date | available | downloading | installing | microsoft-store | error`.
    pub(crate) status: String,
    /// Running application version without leading `v`.
    pub(crate) current_version: String,
    /// Latest detected GitHub Release version without leading `v`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) latest_version: Option<String>,
    /// Target platform release archive filename.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) asset_name: Option<String>,
    /// Release asset size in bytes when reported by upstream.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) total_bytes: Option<u64>,
    /// Downloaded bytes during installation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) downloaded_bytes: Option<u64>,
    /// Percentage progress (0..=100).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) percent: Option<u8>,
    /// Optional human-readable error or status note.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) message: Option<String>,
}

impl SelfUpdateState {
    fn new(status: &str, current_version: String) -> Self {
        Self {
            status: status.to_owned(),
            current_version,
            latest_version: None,
            asset_name: None,
            total_bytes: None,
            downloaded_bytes: None,
            percent: None,
            message: None,
        }
    }
}

/// Manages cached self-update probe state and serializes concurrent checks.
pub struct SelfUpdateManager {
    state: StdMutex<SelfUpdateState>,
    raw_tag: StdMutex<Option<String>>,
    check_lock: AsyncMutex<()>,
}

impl SelfUpdateManager {
    /// Creates an idle updater state initialized with the crate's current version.
    #[must_use]
    pub fn new() -> Self {
        let current = current_clean_version();
        Self {
            state: StdMutex::new(SelfUpdateState::new("idle", current)),
            raw_tag: StdMutex::new(None),
            check_lock: AsyncMutex::new(()),
        }
    }

    /// Returns the most recently observed update state without blocking on network I/O.
    #[must_use]
    pub(crate) fn snapshot(&self) -> SelfUpdateState {
        self.state.lock().map_or_else(
            |_| SelfUpdateState::new("idle", current_clean_version()),
            |g| g.clone(),
        )
    }

    /// Probes GitHub Releases for the latest version, emits `SelfUpdateChanged`, and caches result.
    pub(crate) async fn check(&self, app: &AppHandle) -> SelfUpdateState {
        let _guard = self.check_lock.lock().await;
        let current = current_clean_version();
        let asset_name = resolve_release_asset_name(std::env::consts::OS, std::env::consts::ARCH);

        let checking = SelfUpdateState {
            asset_name: Some(asset_name.clone()),
            ..SelfUpdateState::new("checking", current.clone())
        };
        self.set_state(app, &checking);

        let probed = probe_github_release(&current, &asset_name).await;
        if let Ok(mut tag_guard) = self.raw_tag.lock() {
            *tag_guard = probed.raw_tag;
        }
        info!(
            status = %probed.state.status,
            current = %probed.state.current_version,
            latest = ?probed.state.latest_version,
            "self-update check completed"
        );
        self.set_state(app, &probed.state);
        probed.state
    }

    /// Opens the detected release page in the default browser so the user can upgrade cleanly.
    pub(crate) async fn install(&self, app: &AppHandle) -> SelfUpdateState {
        let current = self.snapshot();
        let state = if matches!(current.status.as_str(), "idle" | "offline" | "error") {
            self.check(app).await
        } else {
            current
        };

        if state.status != "available" {
            return state;
        }

        let raw_tag = self.raw_tag.lock().ok().and_then(|g| g.clone());
        let url = match raw_tag {
            Some(tag) => format!("{REPO_BASE}/releases/tag/{tag}"),
            None => format!("{REPO_BASE}/releases/latest"),
        };
        if let Err(err) = app.opener().open_url(&url, None::<&str>) {
            warn!("failed to open release url ({url}): {err}");
        }
        state
    }

    fn set_state(&self, app: &AppHandle, next: &SelfUpdateState) {
        if let Ok(mut guard) = self.state.lock() {
            *guard = next.clone();
        }
        let _ = app.emit_to(
            "main",
            "desktop-event",
            json!({ "_tag": "SelfUpdateChanged", "state": next }),
        );
    }
}

impl Default for SelfUpdateManager {
    fn default() -> Self {
        Self::new()
    }
}

struct ProbeOutcome {
    state: SelfUpdateState,
    raw_tag: Option<String>,
}

fn current_clean_version() -> String {
    env!("CARGO_PKG_VERSION")
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_owned()
}

fn resolve_release_asset_name(os: &str, arch: &str) -> String {
    let normalized_arch = if arch == "aarch64" || arch == "arm64" {
        "arm64"
    } else {
        "x64"
    };
    match os {
        "macos" => format!("pigu-darwin-{normalized_arch}.tar.gz"),
        "windows" => "pigu-windows-x64.zip".to_owned(),
        _ => format!("pigu-linux-{normalized_arch}.tar.gz"),
    }
}

async fn detect_system_http_proxy() -> Option<String> {
    for key in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                return Some(trimmed.to_owned());
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        let output = tokio::time::timeout(
            Duration::from_secs(2),
            tokio::process::Command::new("/usr/sbin/scutil")
                .arg("--proxy")
                .output(),
        )
        .await
        .ok()
        .and_then(Result::ok);
        if let Some(out) = output
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            if let Some(proxy) = parse_mac_scutil_proxy(&text) {
                return Some(proxy);
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = tokio::process::Command::new("reg.exe");
        cmd.args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings",
        ])
        .creation_flags(0x0800_0000);
        let output = tokio::time::timeout(Duration::from_secs(2), cmd.output())
            .await
            .ok()
            .and_then(Result::ok);
        if let Some(out) = output
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            if let Some(proxy) = parse_windows_reg_proxy(&text) {
                return Some(proxy);
            }
        }
    }

    None
}

fn build_http_client(proxy_url: Option<&str>) -> Option<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .timeout(PROBE_TIMEOUT)
        .user_agent(format!("PiguDesktop/{}", current_clean_version()));
    if let Some(url) = proxy_url {
        match reqwest::Proxy::all(url) {
            Ok(proxy) => {
                builder = builder.proxy(proxy);
            }
            Err(err) => {
                debug!("ignoring invalid system proxy ({url}): {err}");
            }
        }
    }
    builder.build().ok()
}

async fn probe_github_release(current_version: &str, asset_name: &str) -> ProbeOutcome {
    let offline = |latest: Option<String>, raw_tag: Option<String>| ProbeOutcome {
        raw_tag,
        state: SelfUpdateState {
            latest_version: latest,
            asset_name: Some(asset_name.to_owned()),
            ..SelfUpdateState::new("offline", current_version.to_owned())
        },
    };

    let proxy = detect_system_http_proxy().await;
    let Some(client) = build_http_client(proxy.as_deref()) else {
        return offline(None, None);
    };

    let latest_url = format!("{REPO_BASE}/releases/latest");
    let Ok(latest_res) = client.head(&latest_url).send().await else {
        return offline(None, None);
    };
    if !latest_res.status().is_success() {
        return offline(None, None);
    }

    let Some((raw_tag, latest_version)) = parse_release_tag_from_url(latest_res.url().as_str())
    else {
        return offline(None, None);
    };

    if compare_versions(&latest_version, current_version) != Ordering::Greater {
        return ProbeOutcome {
            raw_tag: Some(raw_tag),
            state: SelfUpdateState {
                latest_version: Some(latest_version),
                asset_name: Some(asset_name.to_owned()),
                ..SelfUpdateState::new("up-to-date", current_version.to_owned())
            },
        };
    }

    let asset_url = format!("{REPO_BASE}/releases/download/{raw_tag}/{asset_name}");
    let Ok(asset_res) = client
        .get(&asset_url)
        .header(reqwest::header::RANGE, "bytes=0-0")
        .send()
        .await
    else {
        return offline(Some(latest_version), Some(raw_tag));
    };

    let code = asset_res.status().as_u16();
    if code != 200 && code != 206 {
        return offline(Some(latest_version), Some(raw_tag));
    }
    let total_bytes = parse_total_bytes(asset_res.headers());

    ProbeOutcome {
        raw_tag: Some(raw_tag),
        state: SelfUpdateState {
            latest_version: Some(latest_version),
            asset_name: Some(asset_name.to_owned()),
            total_bytes,
            ..SelfUpdateState::new("available", current_version.to_owned())
        },
    }
}

fn parse_release_tag_from_url(url: &str) -> Option<(String, String)> {
    let lower = url.to_ascii_lowercase();
    let idx = lower.find("/releases/tag/")?;
    let rest = &url[idx + "/releases/tag/".len()..];
    let raw_segment = rest.split(['/', '?', '#']).next().unwrap_or("").trim();
    if raw_segment.is_empty() {
        return None;
    }
    let raw_tag = raw_segment.to_owned();
    let version = raw_tag.trim_start_matches(['v', 'V']).to_owned();
    let parts: Vec<&str> = version.split('-').next().unwrap_or("").split('.').collect();
    if parts.len() < 3
        || !parts
            .iter()
            .take(3)
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    Some((raw_tag, version))
}

fn compare_versions(a: &str, b: &str) -> Ordering {
    let clean_a = a.trim().trim_start_matches(['v', 'V']);
    let clean_b = b.trim().trim_start_matches(['v', 'V']);
    if clean_a == clean_b {
        return Ordering::Equal;
    }

    let (core_a, pre_a) = match clean_a.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (clean_a, None),
    };
    let (core_b, pre_b) = match clean_b.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (clean_b, None),
    };

    let parts_a: Vec<u64> = core_a
        .split('.')
        .map(|p| p.parse::<u64>().unwrap_or(0))
        .collect();
    let parts_b: Vec<u64> = core_b
        .split('.')
        .map(|p| p.parse::<u64>().unwrap_or(0))
        .collect();
    let len = parts_a.len().max(parts_b.len());

    for idx in 0..len {
        let num_a = parts_a.get(idx).copied().unwrap_or(0);
        let num_b = parts_b.get(idx).copied().unwrap_or(0);
        match num_a.cmp(&num_b) {
            Ordering::Equal => {}
            ord => return ord,
        }
    }

    match (pre_a, pre_b) {
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(pa), Some(pb)) => pa.cmp(pb),
        (None, None) => Ordering::Equal,
    }
}

fn parse_total_bytes(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    if let Some(range) = headers
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        && let Some((_, total)) = range.rsplit_once('/')
        && let Ok(parsed) = total.trim().parse::<u64>()
        && parsed > 0
    {
        return Some(parsed);
    }
    if let Some(len) = headers
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        && let Ok(parsed) = len.trim().parse::<u64>()
        && parsed > 1
    {
        return Some(parsed);
    }
    None
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_mac_scutil_proxy(output: &str) -> Option<String> {
    let mut entries = std::collections::HashMap::new();
    for line in output.lines() {
        if let Some((key, val)) = line.split_once(':') {
            let key = key.trim();
            let val = val.trim();
            if !key.is_empty() && !val.is_empty() {
                entries.insert(key, val);
            }
        }
    }
    if entries.get("HTTPSEnable").copied() == Some("1")
        && let (Some(host), Some(port)) = (entries.get("HTTPSProxy"), entries.get("HTTPSPort"))
    {
        return Some(format!("http://{host}:{port}"));
    }
    if entries.get("HTTPEnable").copied() == Some("1")
        && let (Some(host), Some(port)) = (entries.get("HTTPProxy"), entries.get("HTTPPort"))
    {
        return Some(format!("http://{host}:{port}"));
    }
    None
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn parse_windows_reg_proxy(output: &str) -> Option<String> {
    let mut enabled = false;
    let mut server: Option<String> = None;

    for line in output.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 3 {
            continue;
        }
        if parts[0].eq_ignore_ascii_case("ProxyEnable") {
            let val = parts[2].trim();
            enabled = val == "0x1" || val == "1";
        } else if parts[0].eq_ignore_ascii_case("ProxyServer") {
            server = Some(parts[2..].join(" "));
        }
    }

    if !enabled {
        return None;
    }
    let raw = server?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.contains('=') {
        let mut http_val: Option<&str> = None;
        for entry in trimmed.split(';') {
            if let Some((proto, addr)) = entry.split_once('=') {
                let proto = proto.trim();
                let addr = addr.trim();
                if proto.eq_ignore_ascii_case("https") && !addr.is_empty() {
                    return Some(ensure_http_scheme(addr));
                }
                if proto.eq_ignore_ascii_case("http") && !addr.is_empty() {
                    http_val = Some(addr);
                }
            }
        }
        return http_val.map(ensure_http_scheme);
    }

    Some(ensure_http_scheme(trimmed))
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn ensure_http_scheme(addr: &str) -> String {
    if addr.starts_with("http://") || addr.starts_with("https://") {
        addr.to_owned()
    } else {
        format!("http://{addr}")
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn parses_release_tags_from_redirect_url() {
        assert_eq!(
            parse_release_tag_from_url("https://github.com/AntarcticLu/pigu/releases/tag/v1.1.0"),
            Some(("v1.1.0".to_owned(), "1.1.0".to_owned()))
        );
        assert_eq!(
            parse_release_tag_from_url(
                "https://github.com/AntarcticLu/pigu/releases/tag/v1.2.0-beta.1?foo=bar"
            ),
            Some(("v1.2.0-beta.1".to_owned(), "1.2.0-beta.1".to_owned()))
        );
        assert_eq!(
            parse_release_tag_from_url("https://github.com/AntarcticLu/pigu/releases"),
            None
        );
    }

    #[test]
    fn compares_semver_and_prereleases() {
        assert_eq!(compare_versions("1.1.0", "1.1.0"), Ordering::Equal);
        assert_eq!(compare_versions("v1.2.0", "1.1.9"), Ordering::Greater);
        assert_eq!(compare_versions("1.1.0", "1.1.0-beta.1"), Ordering::Greater);
        assert_eq!(compare_versions("1.0.9", "1.1.0"), Ordering::Less);
    }

    #[test]
    fn parses_macos_scutil_proxy_output() {
        let sample = "<dictionary> {\n  HTTPEnable : 1\n  HTTPPort : 7890\n  HTTPProxy : 127.0.0.1\n  HTTPSEnable : 1\n  HTTPSPort : 7897\n  HTTPSProxy : 127.0.0.1\n}\n";
        assert_eq!(
            parse_mac_scutil_proxy(sample).as_deref(),
            Some("http://127.0.0.1:7897")
        );
        assert_eq!(parse_mac_scutil_proxy("HTTPEnable : 0\n"), None);
    }

    #[test]
    fn parses_total_bytes_from_range_or_length() {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert(
            reqwest::header::CONTENT_RANGE,
            reqwest::header::HeaderValue::from_static("bytes 0-0/45678901"),
        );
        assert_eq!(parse_total_bytes(&h), Some(45_678_901));
    }

    #[test]
    fn parses_windows_reg_proxy_output() {
        let sample = "\
HKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings\r
    ProxyEnable    REG_DWORD    0x1\r
    ProxyServer    REG_SZ    127.0.0.1:7890\r
";
        assert_eq!(
            parse_windows_reg_proxy(sample).as_deref(),
            Some("http://127.0.0.1:7890")
        );

        let per_proto = "\
    ProxyEnable    REG_DWORD    0x1\r
    ProxyServer    REG_SZ    http=127.0.0.1:7890;https=127.0.0.1:7897\r
";
        assert_eq!(
            parse_windows_reg_proxy(per_proto).as_deref(),
            Some("http://127.0.0.1:7897")
        );

        let disabled = "\
    ProxyEnable    REG_DWORD    0x0\r
    ProxyServer    REG_SZ    127.0.0.1:7890\r
";
        assert_eq!(parse_windows_reg_proxy(disabled), None);
    }
}
