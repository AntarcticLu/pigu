//! Pigu backend sidecar discovery, lifecycle management, and authenticated loopback proxy.
//!
//! Guarantees that the sidecar password never crosses into the renderer `WebView`: the renderer
//! receives only the local proxy origin (`http://127.0.0.1:<proxyPort>`), while Rust injects
//! `Authorization: Basic ...` on every upstream HTTP, SSE, and WebSocket request.

use std::path::Path;
#[cfg(not(target_os = "android"))]
use std::path::PathBuf;
#[cfg(not(target_os = "android"))]
use std::process::Stdio;
use std::time::Duration;

use base64::Engine;
#[cfg(not(target_os = "android"))]
use rand::Rng;
#[cfg(not(target_os = "android"))]
use tokio::net::TcpListener;
#[cfg(not(target_os = "android"))]
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tracing::info;
#[cfg(not(target_os = "android"))]
use tracing::warn;

use crate::error::{DesktopError, DesktopResult};
use crate::proxy::{LoopbackProxy, ProxyConfig, spawn_loopback_proxy_with_routes};

/// Public sidecar connection info exposed to the renderer (never contains credentials).
#[derive(Debug, Clone, serde::Serialize)]
pub struct SidecarReady {
    /// Authenticated loopback proxy URL safe for the renderer to fetch directly.
    pub url: String,
}

/// Manages the Pigu backend server process and its authenticated loopback reverse proxy.
pub struct SidecarManager {
    inner: Mutex<SidecarInner>,
}

struct SidecarInner {
    ready: Option<SidecarReady>,
    proxy: Option<LoopbackProxy>,
    rust_engine: Option<pigu_server::PiguServerState>,
    #[cfg(not(target_os = "android"))]
    child: Option<Child>,
}

impl SidecarManager {
    /// Creates an uninitialized sidecar manager.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(SidecarInner {
                ready: None,
                proxy: None,
                rust_engine: None,
                #[cfg(not(target_os = "android"))]
                child: None,
            }),
        }
    }

    /// Ensures the backend server and loopback auth proxy are running, returning the proxy URL.
    pub async fn ensure_ready(
        &self,
        resource_dir: Option<&Path>,
        app_data_dir: Option<&Path>,
    ) -> DesktopResult<SidecarReady> {
        let mut guard = self.inner.lock().await;
        if let Some(ready) = &guard.ready {
            return Ok(ready.clone());
        }
        Self::connect_locked(&mut guard, resource_dir, app_data_dir).await
    }

    /// Forces a reconnect (restarting or re-adopting the backend server and proxy only if unhealthy).
    pub async fn reconnect(
        &self,
        resource_dir: Option<&Path>,
        app_data_dir: Option<&Path>,
    ) -> DesktopResult<SidecarReady> {
        let mut guard = self.inner.lock().await;
        if let Some(ready) = &guard.ready
            && check_server_healthy(&ready.url, None).await
        {
            return Ok(ready.clone());
        }
        Self::teardown_locked(&mut guard).await;
        Self::connect_locked(&mut guard, resource_dir, app_data_dir).await
    }

    /// Cleanly shuts down the loopback proxy and any spawned sidecar child process.
    pub async fn shutdown(&self) {
        let mut guard = self.inner.lock().await;
        Self::teardown_locked(&mut guard).await;
    }

    async fn teardown_locked(guard: &mut SidecarInner) {
        guard.ready = None;
        if let Some(mut proxy) = guard.proxy.take() {
            proxy.stop();
        }
        if let Some(engine) = guard.rust_engine.take() {
            engine.shutdown_async().await;
        }
        #[cfg(not(target_os = "android"))]
        if let Some(mut child) = guard.child.take() {
            info!("terminating managed pigu sidecar process");
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
        }
    }

    #[cfg(target_os = "android")]
    async fn connect_locked(
        guard: &mut SidecarInner,
        _resource_dir: Option<&Path>,
        app_data_dir: Option<&Path>,
    ) -> DesktopResult<SidecarReady> {
        let base_dir = app_data_dir
            .map(Path::to_path_buf)
            .or_else(crate::resolve_user_home_dir)
            .unwrap_or_else(std::env::temp_dir);
        let paths = pigu_db::PiguPaths::under(&base_dir);
        let workspace_dir = base_dir.join("workspace");
        for dir in [
            &workspace_dir,
            &paths.home_dir,
            &paths.data_dir,
            &paths.config_dir,
        ] {
            std::fs::create_dir_all(dir)?;
        }
        seed_android_starter_workspace(&workspace_dir);

        let mut config = pigu_server::PiguServerConfig::from_paths(&paths);
        config.default_directory = workspace_dir.clone();

        let db = pigu_db::PiguDb::open(&pigu_db::OpenOptions::fresh(paths.db_path.clone()))
            .map_err(|e| DesktopError::Sidecar(format!("failed opening Android pigu.db: {e}")))?;
        let workspace_str = workspace_dir.to_string_lossy().into_owned();
        let _ = db.upsert_project(&pigu_db::ProjectUpsert {
            id: "pigu-android-workspace".to_owned(),
            canonical: workspace_str,
            vcs: None,
            name: Some("Pigu Workspace".to_owned()),
        });

        let engine = pigu_server::PiguServerState::with_db(config, db);
        if let Some(core) = engine.engine() {
            let _ = core.recover_claimed_sessions().await;
        }
        if let Some(mobile) = engine.mobile() {
            mobile.enable_live_connectors().await;
        }

        let routes = pigu_server::build_standalone_router(engine.clone());
        let proxy = spawn_loopback_proxy_with_routes(
            ProxyConfig {
                upstream_origin: "http://127.0.0.1:1".to_owned(),
                authorization: None,
                isolate_cookies: false,
                html_patcher: None,
                enable_cors: true,
                preserve_host: false,
                preferred_port: None,
            },
            Some(routes),
        )
        .await?;
        let ready = SidecarReady {
            url: proxy.origin.clone(),
        };
        info!(
            proxy = %ready.url,
            workspace = %workspace_dir.display(),
            "pigu embedded Android pure-Rust backend ready"
        );
        guard.ready = Some(ready.clone());
        guard.proxy = Some(proxy);
        guard.rust_engine = Some(engine);
        Ok(ready)
    }

    #[cfg(not(target_os = "android"))]
    async fn connect_locked(
        guard: &mut SidecarInner,
        resource_dir: Option<&Path>,
        _app_data_dir: Option<&Path>,
    ) -> DesktopResult<SidecarReady> {
        // Phase 4 default: embed the pure-Rust `pigu-server` engine directly in-process
        // (zero external Bun/Node sidecar process, ~0 ms startup).
        // Set `PIGU_SERVER_URL` to connect to an external server or `PIGU_LEGACY_SIDECAR=1`
        // to opt back into spawning an external CLI sidecar.
        let use_external_sidecar = std::env::var("PIGU_LEGACY_SIDECAR").is_ok_and(|v| v == "1")
            || std::env::var("PIGU_SERVER_URL").is_ok_and(|v| !v.trim().is_empty());

        if !use_external_sidecar {
            let config = pigu_server::PiguServerConfig::pure_pigu();
            let engine = pigu_server::PiguServerState::open_default(config).map_err(|e| {
                DesktopError::Sidecar(format!("failed opening pure-Rust backend: {e}"))
            })?;
            if let Some(core) = engine.engine() {
                let _ = core.recover_claimed_sessions().await;
            }
            if let Some(mobile) = engine.mobile() {
                mobile.enable_live_connectors().await;
            }
            engine.spawn_startup_external_sync();

            let routes = pigu_server::build_standalone_router(engine.clone());
            let proxy = spawn_loopback_proxy_with_routes(
                ProxyConfig {
                    upstream_origin: "http://127.0.0.1:1".to_owned(),
                    authorization: None,
                    isolate_cookies: false,
                    html_patcher: None,
                    enable_cors: true,
                    preserve_host: false,
                    preferred_port: None,
                },
                Some(routes),
            )
            .await?;
            let ready = SidecarReady {
                url: proxy.origin.clone(),
            };
            info!(
                proxy = %ready.url,
                pure_rust = true,
                "pigu embedded pure-Rust backend ready (zero external sidecar)"
            );
            guard.ready = Some(ready.clone());
            guard.proxy = Some(proxy);
            guard.rust_engine = Some(engine);
            guard.child = None;
            return Ok(ready);
        }

        let (upstream_origin, password, spawned_child) =
            resolve_or_spawn_backend(resource_dir).await?;

        let strangler_enabled =
            !std::env::var("PIGU_DISABLE_RUST_STRANGLER").is_ok_and(|v| v == "1");
        let (rust_engine, strangler_routes) = if strangler_enabled {
            let engine = pigu_server::PiguServerState::stateless(
                pigu_server::PiguServerConfig::for_strangler_fig(),
            );
            let routes = pigu_server::build_strangler_router(engine.clone());
            (Some(engine), Some(routes))
        } else {
            (None, None)
        };

        let authorization = password.as_deref().map(basic_auth_header);
        let proxy = spawn_loopback_proxy_with_routes(
            ProxyConfig {
                upstream_origin: upstream_origin.clone(),
                authorization,
                isolate_cookies: false,
                html_patcher: None,
                enable_cors: true,
                preserve_host: false,
                preferred_port: None,
            },
            strangler_routes,
        )
        .await?;

        let ready = SidecarReady {
            url: proxy.origin.clone(),
        };
        info!(
            upstream = %upstream_origin,
            proxy = %ready.url,
            managed = spawned_child.is_some(),
            rust_strangler = strangler_enabled,
            "pigu sidecar proxy ready"
        );

        guard.ready = Some(ready.clone());
        guard.proxy = Some(proxy);
        guard.rust_engine = rust_engine;
        guard.child = spawned_child;
        Ok(ready)
    }
}

impl Default for SidecarManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "android")]
fn seed_android_starter_workspace(workspace_dir: &Path) {
    let has_entries = std::fs::read_dir(workspace_dir)
        .ok()
        .and_then(|mut it| it.next())
        .is_some();
    if has_entries {
        return;
    }
    let starter_notebook = r##"{
 "cells": [
  {
   "cell_type": "markdown",
   "id": "welcome-md",
   "metadata": {},
   "source": [
    "# Pigu Workspace (Android)\n",
    "\n",
    "Run Python cells locally with on-demand **Pyodide (WASM)**, or connect to a remote Linux/macOS server via **SSH**."
   ]
  },
  {
   "cell_type": "code",
   "execution_count": null,
   "id": "welcome-code",
   "metadata": {},
   "outputs": [],
   "source": [
    "import sys, math\n",
    "print(f\"Hello from Python {sys.version.split()[0]} on Pigu Android!\")\n",
    "[round(math.sin(x * math.pi / 4), 3) for x in range(5)]"
   ]
  }
 ],
 "metadata": {
  "kernelspec": {
   "display_name": "Python 3 (WASM)",
   "language": "python",
   "name": "python3"
  },
  "language_info": {
   "name": "python"
  }
 },
 "nbformat": 4,
 "nbformat_minor": 5
}
"##;
    let starter_py = r#"# Quick Python script — tap Run to execute locally via Pyodide WASM
def fib(n: int) -> list[int]:
    seq = [0, 1]
    for _ in range(max(0, n - 2)):
        seq.append(seq[-1] + seq[-2])
    return seq[:n]

print("Fibonacci(10):", fib(10))
"#;
    let _ = std::fs::write(workspace_dir.join("welcome.ipynb"), starter_notebook);
    let _ = std::fs::write(workspace_dir.join("hello.py"), starter_py);
}

fn basic_auth_header(password: &str) -> String {
    let raw = format!("opencode:{password}");
    let encoded = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
    format!("Basic {encoded}")
}

#[cfg(not(target_os = "android"))]
fn generate_secret_hex() -> String {
    let mut bytes = [0_u8; 24];
    rand::rng().fill(&mut bytes);
    hex::encode(bytes)
}

#[cfg(not(target_os = "android"))]
async fn resolve_or_spawn_backend(
    resource_dir: Option<&Path>,
) -> DesktopResult<(String, Option<String>, Option<Child>)> {
    if let Ok(explicit_url) = std::env::var("PIGU_SERVER_URL")
        && !explicit_url.trim().is_empty()
    {
        let password = std::env::var("PIGU_SERVER_PASSWORD")
            .ok()
            .filter(|v| !v.is_empty());
        return Ok((explicit_url.trim().to_owned(), password, None));
    }

    let cli = resolve_cli_command(resource_dir)?;
    let isolated = std::env::var("PIGU_ISOLATED_SERVER").is_ok_and(|v| v == "1");

    if !isolated && let Some((url, pw)) = probe_running_service(&cli).await {
        return Ok((url, pw, None));
    }

    spawn_managed_server(&cli).await
}

#[cfg(not(target_os = "android"))]
struct CliCommand {
    program: PathBuf,
    prefix_args: Vec<String>,
}

#[cfg(not(target_os = "android"))]
fn resolve_cli_command(resource_dir: Option<&Path>) -> DesktopResult<CliCommand> {
    if let Ok(explicit_bin) = std::env::var("PIGU_CLI_BIN")
        && Path::new(&explicit_bin).is_file()
    {
        return Ok(CliCommand {
            program: PathBuf::from(explicit_bin),
            prefix_args: Vec::new(),
        });
    }

    let exe_names: &[&str] = if cfg!(windows) {
        &["pigu.exe", "opencode-cli.exe"]
    } else {
        &["pigu", "opencode-cli"]
    };

    if let Some(res_dir) = resource_dir {
        for exe_name in exe_names {
            let bundled = res_dir.join(exe_name);
            if bundled.is_file() {
                return Ok(CliCommand {
                    program: bundled,
                    prefix_args: Vec::new(),
                });
            }
        }
    }

    if let Ok(exe_path) = std::env::current_exe()
        && let Some(exe_dir) = exe_path.parent()
    {
        for exe_name in exe_names {
            for rel in [
                exe_dir.join("resources").join(exe_name),
                exe_dir.join(exe_name),
            ] {
                if rel.is_file() {
                    return Ok(CliCommand {
                        program: rel,
                        prefix_args: Vec::new(),
                    });
                }
            }
        }
    }

    if let Ok(dev_dir) = std::env::var("PIGU_DEV_CLI_DIR")
        && Path::new(&dev_dir).is_dir()
    {
        return Ok(CliCommand {
            program: PathBuf::from("bun"),
            prefix_args: vec!["run".into(), "--cwd".into(), dev_dir, "src/index.ts".into()],
        });
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    let user_home = crate::resolve_user_home_dir();
    if let Some(home) = user_home {
        if cfg!(windows) {
            candidates.push(home.join(".opencode").join("bin").join("pigu.exe"));
            candidates.push(home.join(".opencode").join("bin").join("opencode.exe"));
            candidates.push(home.join(".opencode").join("bin").join("opencode-cli.exe"));
            candidates.push(home.join(".pigu").join("bin").join("pigu.exe"));
        } else {
            candidates.push(home.join(".opencode/bin/pigu"));
            candidates.push(home.join(".opencode/bin/opencode"));
            candidates.push(home.join(".pigu/bin/pigu"));
        }
    }
    if cfg!(target_os = "macos") {
        candidates.push(PathBuf::from(
            "/Applications/Pigu.app/Contents/Resources/opencode-cli",
        ));
    }

    for candidate in candidates {
        if candidate.is_file() {
            return Ok(CliCommand {
                program: candidate,
                prefix_args: Vec::new(),
            });
        }
    }

    if let Some(found) = find_on_path("pigu").or_else(|| find_on_path("opencode")) {
        return Ok(CliCommand {
            program: found,
            prefix_args: Vec::new(),
        });
    }

    Err(DesktopError::Sidecar(
        "could not locate pigu/opencode CLI binary (set PIGU_CLI_BIN or PIGU_SERVER_URL)".into(),
    ))
}

#[cfg(not(target_os = "android"))]
fn find_on_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    let candidates: Vec<String> = if cfg!(windows) {
        vec![
            format!("{name}.exe"),
            format!("{name}.cmd"),
            name.to_owned(),
        ]
    } else {
        vec![name.to_owned()]
    };
    for dir in std::env::split_paths(&path_var) {
        for entry in &candidates {
            let full = dir.join(entry);
            if full.is_file() {
                return Some(full);
            }
        }
    }
    None
}

#[cfg(not(target_os = "android"))]
fn build_hidden_command(program: &Path) -> Command {
    let cmd = Command::new(program);
    #[cfg(windows)]
    let cmd = {
        use std::os::windows::process::CommandExt;
        let mut c = cmd;
        c.creation_flags(0x0800_0000);
        c
    };
    cmd
}

#[cfg(not(target_os = "android"))]
async fn probe_running_service(cli: &CliCommand) -> Option<(String, Option<String>)> {
    let mut status_cmd = build_hidden_command(&cli.program);
    let status_out = status_cmd
        .args(&cli.prefix_args)
        .args(["service", "status"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;

    if !status_out.status.success() {
        return None;
    }

    let url = String::from_utf8_lossy(&status_out.stdout)
        .trim()
        .to_owned();
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return None;
    }

    let mut pw_cmd = build_hidden_command(&cli.program);
    let pw_out = pw_cmd
        .args(&cli.prefix_args)
        .args(["service", "get", "password"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .ok();

    let password = pw_out
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty());

    if check_server_healthy(&url, password.as_deref()).await {
        info!(url = %url, "adopted running pigu background service");
        return Some((url, password));
    }

    None
}

#[cfg(not(target_os = "android"))]
async fn spawn_managed_server(
    cli: &CliCommand,
) -> DesktopResult<(String, Option<String>, Option<Child>)> {
    let port = pick_free_loopback_port().await?;
    let password = generate_secret_hex();
    let origin = format!("http://127.0.0.1:{port}");

    info!(
        program = %cli.program.display(),
        port,
        "spawning managed pigu serve sidecar"
    );

    let mut cmd = build_hidden_command(&cli.program);
    cmd.args(&cli.prefix_args)
        .args([
            "serve",
            "--hostname",
            "127.0.0.1",
            "--port",
            &port.to_string(),
        ])
        .env("OPENCODE_CLIENT", "desktop")
        .env("OPENCODE_SERVER_PASSWORD", &password)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let mut child = cmd.spawn().map_err(|err| {
        DesktopError::Sidecar(format!(
            "failed to spawn {} serve: {err}",
            cli.program.display()
        ))
    })?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(DesktopError::Sidecar(format!(
                "pigu serve exited prematurely with status {status}"
            )));
        }
        if check_server_healthy(&origin, Some(&password)).await {
            return Ok((origin, Some(password), Some(child)));
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    warn!("timed out waiting for pigu serve health check; killing child");
    let _ = child.start_kill();
    let _ = child.wait().await;
    Err(DesktopError::Sidecar(
        "timed out waiting for pigu serve to become ready".into(),
    ))
}

#[cfg(not(target_os = "android"))]
async fn pick_free_loopback_port() -> DesktopResult<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    Ok(listener.local_addr()?.port())
}

async fn check_server_healthy(origin: &str, password: Option<&str>) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(800))
        .build()
    else {
        return false;
    };

    let url = format!("{}/global/health", origin.trim_end_matches('/'));
    let mut req = client.get(&url);
    if let Some(pw) = password {
        req = req.header(reqwest::header::AUTHORIZATION, basic_auth_header(pw));
    }

    match req.send().await {
        Ok(resp) => resp.status().is_success() || resp.status().as_u16() == 404,
        Err(_) => false,
    }
}
