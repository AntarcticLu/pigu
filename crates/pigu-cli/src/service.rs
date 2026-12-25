//! Managed background daemon lifecycle (`pigu service start|stop|restart|status|get`).
//!
//! Writes `${XDG_STATE_HOME:-$HOME/.local/state}/pigu/service.json` with exact compatibility
//! for Pigu Desktop's SSH remote discovery (`url`, `password`, `version`, `pid`).

use std::fs::OpenOptions;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Persisted registration written to `~/.local/state/pigu/service.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ServiceRegistration {
    /// Loopback HTTP origin (`http://127.0.0.1:<port>`).
    pub(crate) url: String,
    /// Random HTTP Basic Auth password protecting the local daemon.
    pub(crate) password: String,
    /// Pigu binary version string (`env!("CARGO_PKG_VERSION")`).
    pub(crate) version: String,
    /// OS process ID of the running `pigu serve` daemon.
    pub(crate) pid: u32,
}

/// Resolves `${XDG_STATE_HOME:-$HOME/.local/state}/pigu`.
pub(crate) fn state_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_STATE_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg.trim()).join("pigu");
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map_or_else(|| PathBuf::from("."), PathBuf::from);
    home.join(".local").join("state").join("pigu")
}

/// Resolves the legacy pre-1.2 `${XDG_STATE_HOME:-$HOME/.local/state}/opencode` state dir.
fn legacy_opencode_state_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_STATE_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg.trim()).join("opencode");
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map_or_else(|| PathBuf::from("."), PathBuf::from);
    home.join(".local").join("state").join("opencode")
}

/// Retires any leftover legacy `opencode/service.json` daemon (such as pre-1.2 `v1.1.0`
/// `serve --service` processes) so stale daemons cannot hijack SSH remote discovery.
async fn retire_legacy_opencode_daemon(dir: &Path) {
    if dir != state_dir() {
        return;
    }
    let legacy_dir = legacy_opencode_state_dir();
    if let Some(reg) = read_registration(&legacy_dir)
        && reg.pid > 0
        && reg.pid != std::process::id()
        && process_alive(reg.pid)
    {
        terminate_process(reg.pid);
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && process_alive(reg.pid) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    remove_registration(&legacy_dir);
}

/// Path to the daemon registration JSON file.
pub(crate) fn registration_path(dir: &Path) -> PathBuf {
    dir.join("service.json")
}

/// Reads and parses `service.json` if present and valid.
pub(crate) fn read_registration(dir: &Path) -> Option<ServiceRegistration> {
    let raw = std::fs::read_to_string(registration_path(dir)).ok()?;
    serde_json::from_str::<ServiceRegistration>(&raw).ok()
}

/// Atomically writes `service.json` with restrictive `0600` permissions on Unix.
pub(crate) fn write_registration(dir: &Path, reg: &ServiceRegistration) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let target = registration_path(dir);
    let tmp = dir.join(format!(".service.json.tmp.{}", Uuid::new_v4().simple()));
    let json = serde_json::to_string(reg)?;
    std::fs::write(&tmp, json.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, &target)?;
    Ok(())
}

/// Removes `service.json` if present.
pub(crate) fn remove_registration(dir: &Path) {
    let _ = std::fs::remove_file(registration_path(dir));
}

/// Probes whether a registered daemon is currently alive and responding on `/global/health`.
pub(crate) async fn check_daemon_healthy(reg: &ServiceRegistration) -> bool {
    if reg.pid == 0 || !process_alive(reg.pid) {
        return false;
    }
    probe_health(&reg.url, &reg.password).await
}

async fn probe_health(url: &str, password: &str) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(800))
        .build()
    else {
        return false;
    };
    let endpoint = format!("{}/global/health", url.trim_end_matches('/'));
    let mut req = client.get(&endpoint);
    if !password.is_empty() {
        let encoded =
            base64::engine::general_purpose::STANDARD.encode(format!("pigu:{password}").as_bytes());
        req = req.header(reqwest::header::AUTHORIZATION, format!("Basic {encoded}"));
    }
    req.send()
        .await
        .is_ok_and(|resp| resp.status().is_success())
}

/// Checks if a PID exists without using `unsafe`.
fn process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        let mut cmd = Command::new("tasklist");
        cmd.creation_flags(0x0800_0000);
        cmd.args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).contains(&pid.to_string()))
    }
}

/// Sends a graceful termination signal to a daemon PID without using `unsafe`.
fn terminate_process(pid: u32) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        let mut cmd = Command::new("taskkill");
        cmd.creation_flags(0x0800_0000);
        let _ = cmd
            .args(["/PID", &pid.to_string(), "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn pick_free_loopback_port() -> Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    Ok(listener.local_addr()?.port())
}

fn generate_password() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

/// Returns the active healthy registration, cleaning up any stale file if dead.
pub(crate) async fn active_registration(dir: &Path) -> Option<ServiceRegistration> {
    let reg = read_registration(dir)?;
    if check_daemon_healthy(&reg).await {
        return Some(reg);
    }
    remove_registration(dir);
    None
}

/// Starts the detached `pigu serve` daemon if not already running and returns its registration.
pub(crate) async fn start_daemon(
    dir: &Path,
    hostname: &str,
    port: Option<u16>,
    data_dir: Option<&Path>,
) -> Result<ServiceRegistration> {
    retire_legacy_opencode_daemon(dir).await;
    if let Some(existing) = active_registration(dir).await {
        return Ok(existing);
    }

    std::fs::create_dir_all(dir)?;
    let chosen_port = match port.filter(|&p| p > 0) {
        Some(p) => p,
        None => pick_free_loopback_port()?,
    };
    let password = generate_password();
    let url = format!("http://{hostname}:{chosen_port}");
    let exe = std::env::current_exe().context("failed resolving current pigu executable path")?;
    let log_path = dir.join("service.log");
    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .context("failed opening service.log")?;
    let log_err = log_file.try_clone()?;

    let mut cmd = Command::new(&exe);
    cmd.args([
        "serve",
        "--hostname",
        hostname,
        "--port",
        &chosen_port.to_string(),
    ]);
    if let Some(dd) = data_dir {
        cmd.arg("--data-dir").arg(dd);
    }
    cmd.env("PIGU_SERVER_PASSWORD", &password)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_err));

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // Detach into its own process group so SSH session exit never SIGHUPs the daemon.
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // DETACHED_PROCESS (0x0000_0008) | CREATE_NO_WINDOW (0x0800_0000)
        cmd.creation_flags(0x0800_0008);
    }

    let mut child = cmd.spawn().context("failed spawning pigu serve daemon")?;
    let pid = child.id();

    // Allow generous startup headroom for first-run migration of large legacy SQLite databases
    // (e.g. 800 MB+ `opencode-local.db` on remote Linux hosts).
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if let Ok(Some(exit)) = child.try_wait() {
            bail!(
                "pigu service exited prematurely ({exit}); check {}",
                log_path.display()
            );
        }
        if probe_health(&url, &password).await {
            let reg = ServiceRegistration {
                url,
                password,
                version: env!("CARGO_PKG_VERSION").to_owned(),
                pid,
            };
            write_registration(dir, &reg)?;
            return Ok(reg);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let _ = child.kill();
    let _ = child.wait();
    bail!(
        "timed out waiting for pigu service to become healthy; check {}",
        log_path.display()
    );
}

/// Stops the managed background daemon if running and cleans up `service.json`.
pub(crate) async fn stop_daemon(dir: &Path) -> bool {
    retire_legacy_opencode_daemon(dir).await;
    let Some(reg) = read_registration(dir) else {
        return false;
    };
    let was_running = reg.pid > 0 && process_alive(reg.pid);
    if was_running {
        terminate_process(reg.pid);
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && process_alive(reg.pid) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    remove_registration(dir);
    was_running
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn roundtrips_service_registration_json_matching_ssh_contract() {
        let dir = TempDir::new().unwrap();
        let reg = ServiceRegistration {
            url: "http://127.0.0.1:41234".into(),
            password: "secret-pw".into(),
            version: "1.2.0".into(),
            pid: 999,
        };
        write_registration(dir.path(), &reg).unwrap();
        let raw = std::fs::read_to_string(registration_path(dir.path())).unwrap();
        let val: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(val["url"], "http://127.0.0.1:41234");
        assert_eq!(val["password"], "secret-pw");
        assert_eq!(val["version"], "1.2.0");
        assert_eq!(val["pid"], 999);

        let loaded = read_registration(dir.path()).unwrap();
        assert_eq!(loaded, reg);
        remove_registration(dir.path());
        assert!(read_registration(dir.path()).is_none());
    }
}
