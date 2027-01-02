//! Desktop self-update version probing and in-place automatic upgrade against GitHub Releases.
//!
//! Mirrors `packages/desktop/src/main/service/self-update.ts` in pure Rust:
//! - Probes GitHub Releases (respecting macOS/Windows system proxies) for newer versions.
//! - Downloads the platform release archive with throttled `downloading` percentage events.
//! - Validates archive integrity and extracted binary structure (`Pigu.app`, `Pigu.exe`, or `pigu`).
//! - Stages a detached OS-native updater script that waits for process exit, syncs the bundled
//!   `pigu` CLI, atomically swaps the application with rollback safety, and automatically relaunches.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde::Serialize;
use serde_json::json;
use tauri::{AppHandle, Emitter};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex as AsyncMutex;
use tracing::{debug, info, warn};

const REPO_BASE: &str = "https://github.com/AntarcticLu/pigu";
const PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);
const MIN_DESKTOP_ARCHIVE_BYTES: u64 = 10 * 1024 * 1024;
const MIN_LINUX_ARCHIVE_BYTES: u64 = 2 * 1024 * 1024;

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

/// Manages cached self-update probe state and serializes concurrent checks and installs.
pub struct SelfUpdateManager {
    state: StdMutex<SelfUpdateState>,
    raw_tag: StdMutex<Option<String>>,
    check_lock: AsyncMutex<()>,
    install_lock: AsyncMutex<()>,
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
            install_lock: AsyncMutex::new(()),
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
        let current_snap = self.snapshot();
        if matches!(current_snap.status.as_str(), "downloading" | "installing") {
            return current_snap;
        }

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

    /// Downloads the latest GitHub Release archive with live progress, atomically replaces the
    /// installed desktop app and bundled `pigu` CLI, and relaunches automatically.
    pub(crate) async fn install(&self, app: &AppHandle) -> SelfUpdateState {
        let _install_guard = self.install_lock.lock().await;
        let current = self.snapshot();
        if matches!(current.status.as_str(), "downloading" | "installing") {
            return current;
        }

        let state = if current.status == "available"
            && current.latest_version.is_some()
            && current.asset_name.is_some()
        {
            current
        } else {
            self.check(app).await
        };

        if state.status != "available" {
            return state;
        }

        let Some(latest_version) = state.latest_version.clone() else {
            return state;
        };
        let Some(asset_name) = state.asset_name.clone() else {
            return state;
        };
        let raw_tag = self
            .raw_tag
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .unwrap_or_else(|| format!("v{latest_version}"));
        let download_url = format!("{REPO_BASE}/releases/download/{raw_tag}/{asset_name}");

        match self
            .download_and_stage(
                app,
                &download_url,
                &latest_version,
                &asset_name,
                state.total_bytes,
            )
            .await
        {
            Ok(final_state) => final_state,
            Err(err) => {
                warn!("self-update installation failed: {err}");
                let failed = SelfUpdateState {
                    latest_version: Some(latest_version),
                    asset_name: Some(asset_name),
                    message: Some(err),
                    ..SelfUpdateState::new("error", current_clean_version())
                };
                self.set_state(app, &failed);
                failed
            }
        }
    }

    async fn download_and_stage(
        &self,
        app: &AppHandle,
        download_url: &str,
        latest_version: &str,
        asset_name: &str,
        expected_bytes: Option<u64>,
    ) -> Result<SelfUpdateState, String> {
        let exe_path = std::env::current_exe().map_err(|e| format!("无法获取当前应用路径: {e}"))?;
        ensure_packaged_executable(&exe_path)?;

        let stage_dir = std::env::temp_dir().join(format!(
            "pigu-self-update-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let archive_path = stage_dir.join(asset_name);
        let extract_dir = stage_dir.join("extracted");

        std::fs::create_dir_all(&stage_dir).map_err(|e| format!("创建临时升级目录失败: {e}"))?;

        let result: Result<SelfUpdateState, String> = async {
            let downloaded_bytes = self
                .download_archive_with_progress(
                    app,
                    download_url,
                    &archive_path,
                    latest_version,
                    asset_name,
                    expected_bytes,
                )
                .await?;

            let installing = SelfUpdateState {
                latest_version: Some(latest_version.to_owned()),
                asset_name: Some(asset_name.to_owned()),
                total_bytes: Some(downloaded_bytes),
                downloaded_bytes: Some(downloaded_bytes),
                percent: Some(100),
                ..SelfUpdateState::new("installing", current_clean_version())
            };
            self.set_state(app, &installing);

            #[cfg(target_os = "macos")]
            {
                stage_macos_update(app, &exe_path, &archive_path, &extract_dir, &stage_dir).await?;
                Ok(self.snapshot())
            }

            #[cfg(target_os = "windows")]
            {
                stage_windows_update(
                    app,
                    &exe_path,
                    &archive_path,
                    &extract_dir,
                    &stage_dir,
                    latest_version,
                )
                .await?;
                Ok(self.snapshot())
            }

            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            {
                stage_linux_update(app, &archive_path, &extract_dir, &stage_dir).await?;
                Ok(self.snapshot())
            }
        }
        .await;

        if result.is_err() {
            let _ = std::fs::remove_dir_all(&stage_dir);
        }
        result
    }

    async fn download_archive_with_progress(
        &self,
        app: &AppHandle,
        download_url: &str,
        archive_path: &Path,
        latest_version: &str,
        asset_name: &str,
        expected_bytes: Option<u64>,
    ) -> Result<u64, String> {
        let current = current_clean_version();
        self.set_state(
            app,
            &SelfUpdateState {
                latest_version: Some(latest_version.to_owned()),
                asset_name: Some(asset_name.to_owned()),
                total_bytes: expected_bytes,
                downloaded_bytes: Some(0),
                percent: Some(0),
                ..SelfUpdateState::new("downloading", current.clone())
            },
        );

        let proxy = detect_system_http_proxy().await;
        let res = fetch_download_with_proxy_fallback(download_url, proxy.as_deref()).await?;

        if !res.status().is_success() {
            return Err(format!("下载更新包失败 (HTTP {})", res.status()));
        }

        let total_bytes = parse_total_bytes(res.headers()).or(expected_bytes);
        let mut file = tokio::fs::File::create(archive_path)
            .await
            .map_err(|e| format!("创建临时更新包文件失败: {e}"))?;

        let mut stream = res.bytes_stream();
        let mut downloaded_bytes: u64 = 0;
        let mut last_emit = Instant::now();

        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res.map_err(|e| format!("下载更新包中断: {e}"))?;
            if chunk.is_empty() {
                continue;
            }
            file.write_all(&chunk)
                .await
                .map_err(|e| format!("写入更新包失败: {e}"))?;
            downloaded_bytes = downloaded_bytes.saturating_add(chunk.len() as u64);

            if last_emit.elapsed() >= Duration::from_millis(120) {
                last_emit = Instant::now();
                let percent = total_bytes.map(|tot| {
                    let pct = downloaded_bytes
                        .saturating_mul(100)
                        .checked_div(tot)
                        .unwrap_or(0);
                    u8::try_from(pct.min(99)).unwrap_or(99)
                });
                self.set_state(
                    app,
                    &SelfUpdateState {
                        latest_version: Some(latest_version.to_owned()),
                        asset_name: Some(asset_name.to_owned()),
                        total_bytes,
                        downloaded_bytes: Some(downloaded_bytes),
                        percent,
                        ..SelfUpdateState::new("downloading", current.clone())
                    },
                );
            }
        }

        file.flush()
            .await
            .map_err(|e| format!("刷新更新包文件失败: {e}"))?;
        drop(file);

        let min_bytes = if cfg!(any(target_os = "macos", target_os = "windows")) {
            MIN_DESKTOP_ARCHIVE_BYTES
        } else {
            MIN_LINUX_ARCHIVE_BYTES
        };
        if downloaded_bytes < min_bytes {
            return Err(format!(
                "下载的更新包体积异常 ({downloaded_bytes} bytes)，已取消安装"
            ));
        }
        if let Some(expected) = total_bytes
            && downloaded_bytes != expected
        {
            return Err(format!(
                "更新包下载不完整 ({downloaded_bytes}/{expected} bytes)，请重试"
            ));
        }

        Ok(downloaded_bytes)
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

/// Ensures we do not attempt an in-place self-replace when running an unpacked `cargo run` dev binary.
fn ensure_packaged_executable(exe_path: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        if resolve_mac_app_bundle_path(exe_path).is_none() {
            return Err("开发模式不支持原地替换安装包，请在正式打包版 Pigu.app 中使用".to_owned());
        }
    }
    #[cfg(target_os = "windows")]
    {
        let normalized = exe_path.to_string_lossy().to_ascii_lowercase();
        if normalized.contains(r"\target\debug\")
            || normalized.contains(r"\pigu-tauri-target\debug\")
        {
            return Err("开发模式不支持原地替换安装包，请在正式打包版 Pigu.exe 中使用".to_owned());
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = exe_path;
    }
    Ok(())
}

/// Resolves the enclosing `*.app` bundle root from a macOS executable path such as
/// `/Applications/Pigu.app/Contents/MacOS/Pigu`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn resolve_mac_app_bundle_path(exe_path: &Path) -> Option<PathBuf> {
    for ancestor in exe_path.ancestors() {
        if ancestor
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
        {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

/// Resolves the target Windows installation directory, relocating out of `%TEMP%` into
/// `%LOCALAPPDATA%\Pigu` when the user ran the portable binary directly from a temporary folder.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn resolve_windows_install_dir(
    exe_path: &Path,
    temp_dir: &Path,
    local_app_data: Option<&str>,
) -> (PathBuf, bool) {
    let raw_exe = exe_path.to_string_lossy();
    let exe_dir_str = raw_exe
        .rsplit_once(['\\', '/'])
        .map_or(".", |(parent, _)| parent);
    let norm_exe = exe_dir_str.replace('/', "\\").to_ascii_lowercase();
    let norm_temp = temp_dir
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase();

    if !norm_temp.is_empty()
        && norm_exe.starts_with(&norm_temp)
        && let Some(local) = local_app_data.map(str::trim).filter(|s| !s.is_empty())
    {
        let sep = if local.contains('\\') { "\\" } else { "/" };
        let clean = local.trim_end_matches(['\\', '/']);
        return (PathBuf::from(format!("{clean}{sep}Pigu")), true);
    }
    (PathBuf::from(exe_dir_str), false)
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn build_macos_apply_script() -> &'static str {
    concat!(
        "#!/bin/sh\n",
        "APP_PID=\"$1\"\n",
        "SRC_APP=\"$2\"\n",
        "DEST_APP=\"$3\"\n",
        "STAGE_DIR=\"$4\"\n",
        "i=0\n",
        "while kill -0 \"$APP_PID\" 2>/dev/null && [ \"$i\" -lt 100 ]; do\n",
        "  sleep 0.2\n",
        "  i=$((i + 1))\n",
        "done\n",
        "CLI_SRC=\"$SRC_APP/Contents/Resources/pigu\"\n",
        "if [ ! -f \"$CLI_SRC\" ]; then CLI_SRC=\"$SRC_APP/Contents/Resources/opencode-cli\"; fi\n",
        "if [ -f \"$CLI_SRC\" ]; then\n",
        "  mkdir -p \"$HOME/.pigu/bin\" \"$HOME/.opencode/bin\" \"$HOME/.local/bin\" 2>/dev/null || true\n",
        "  cp -f \"$CLI_SRC\" \"$HOME/.pigu/bin/.pigu.tmp.$$\" && chmod 755 \"$HOME/.pigu/bin/.pigu.tmp.$$\" && mv -f \"$HOME/.pigu/bin/.pigu.tmp.$$\" \"$HOME/.pigu/bin/pigu\"\n",
        "  ln -sf \"$HOME/.pigu/bin/pigu\" \"$HOME/.opencode/bin/pigu\" 2>/dev/null || true\n",
        "  ln -sf \"$HOME/.pigu/bin/pigu\" \"$HOME/.opencode/bin/opencode\" 2>/dev/null || true\n",
        "  ln -sf \"$HOME/.pigu/bin/pigu\" \"$HOME/.local/bin/pigu\" 2>/dev/null || true\n",
        "  \"$HOME/.pigu/bin/pigu\" service stop >/dev/null 2>&1 || true\n",
        "  pkill -f \"pigu.*serve --service\" >/dev/null 2>&1 || true\n",
        "fi\n",
        "DEST_PARENT=\"$(dirname \"$DEST_APP\")\"\n",
        "if [ ! -w \"$DEST_PARENT\" ]; then\n",
        "  mkdir -p \"$HOME/Applications\" 2>/dev/null || true\n",
        "  DEST_APP=\"$HOME/Applications/Pigu.app\"\n",
        "fi\n",
        "BACKUP_APP=\"${DEST_APP}.bak.$$\"\n",
        "if [ -d \"$DEST_APP\" ]; then\n",
        "  mv \"$DEST_APP\" \"$BACKUP_APP\" 2>/dev/null || rm -rf \"$DEST_APP\"\n",
        "fi\n",
        "if mv \"$SRC_APP\" \"$DEST_APP\" 2>/dev/null || cp -R \"$SRC_APP\" \"$DEST_APP\"; then\n",
        "  xattr -cr \"$DEST_APP\" 2>/dev/null || true\n",
        "  rm -rf \"$BACKUP_APP\" \"$STAGE_DIR\" 2>/dev/null || true\n",
        "  open -n \"$DEST_APP\"\n",
        "else\n",
        "  if [ -d \"$BACKUP_APP\" ] && [ ! -d \"$DEST_APP\" ]; then\n",
        "    mv \"$BACKUP_APP\" \"$DEST_APP\" 2>/dev/null || true\n",
        "  fi\n",
        "fi\n",
    )
}

#[cfg(target_os = "macos")]
async fn stage_macos_update(
    app: &AppHandle,
    exe_path: &Path,
    archive_path: &Path,
    extract_dir: &Path,
    stage_dir: &Path,
) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;

    std::fs::create_dir_all(extract_dir).map_err(|e| format!("创建解压目录失败: {e}"))?;
    let tar_out = tokio::time::timeout(
        Duration::from_secs(120),
        tokio::process::Command::new("/usr/bin/tar")
            .args([
                "-xzf",
                &archive_path.display().to_string(),
                "-C",
                &extract_dir.display().to_string(),
            ])
            .output(),
    )
    .await
    .map_err(|_| "解压更新包超时".to_owned())?
    .map_err(|e| format!("执行 tar 解压失败: {e}"))?;

    if !tar_out.status.success() {
        let stderr = String::from_utf8_lossy(&tar_out.stderr);
        return Err(format!("解压更新包失败: {}", stderr.trim()));
    }

    let extracted_app = std::fs::read_dir(extract_dir)
        .map_err(|e| format!("读取解压目录失败: {e}"))?
        .flatten()
        .map(|entry| entry.path())
        .find(|p| {
            p.is_dir()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("app"))
        })
        .ok_or_else(|| "更新包内未找到 macOS 应用包 (.app)".to_owned())?;

    let main_bin = extracted_app.join("Contents").join("MacOS").join("Pigu");
    if !main_bin.is_file() {
        return Err("更新包结构校验失败（缺少 Contents/MacOS/Pigu）".to_owned());
    }

    let target_app = resolve_mac_app_bundle_path(exe_path)
        .unwrap_or_else(|| PathBuf::from("/Applications/Pigu.app"));
    let script_path = stage_dir.join("apply-update.sh");
    std::fs::write(&script_path, build_macos_apply_script())
        .map_err(|e| format!("写入升级脚本失败: {e}"))?;
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("设置升级脚本权限失败: {e}"))?;

    let mut cmd = std::process::Command::new("/bin/sh");
    cmd.arg(&script_path)
        .arg(std::process::id().to_string())
        .arg(&extracted_app)
        .arg(&target_app)
        .arg(stage_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0);

    cmd.spawn()
        .map_err(|e| format!("启动后台替换脚本失败: {e}"))?;

    info!(
        target = %target_app.display(),
        "staged macOS in-place self-update; exiting to complete swap and relaunch"
    );

    let app_handle = app.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(180)).await;
        app_handle.exit(0);
    });
    Ok(())
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn build_windows_apply_script() -> &'static str {
    concat!(
        "param([string]$ConfigPath)\r\n",
        "$ErrorActionPreference = 'SilentlyContinue'\r\n",
        "$ProgressPreference = 'SilentlyContinue'\r\n",
        "\r\n",
        "if (-not $ConfigPath -or -not [System.IO.File]::Exists($ConfigPath)) { exit 1 }\r\n",
        "$cfg = [System.IO.File]::ReadAllText($ConfigPath, [System.Text.Encoding]::UTF8) | ConvertFrom-Json\r\n",
        "$srcDir = [string]$cfg.sourceDir\r\n",
        "$targetDir = [string]$cfg.targetDir\r\n",
        "$stageDir = [string]$cfg.stageDir\r\n",
        "$userHome = [string]$cfg.userHome\r\n",
        "$appPid = [int]$cfg.appPid\r\n",
        "\r\n",
        "if ($appPid -gt 0) {\r\n",
        "  Wait-Process -Id $appPid -Timeout 20 -ErrorAction SilentlyContinue\r\n",
        "}\r\n",
        "\r\n",
        "$cliCandidates = @(\r\n",
        "  (Join-Path $targetDir 'resources\\pigu.exe'),\r\n",
        "  (Join-Path $userHome '.pigu\\bin\\pigu.exe'),\r\n",
        "  (Join-Path $srcDir 'resources\\pigu.exe')\r\n",
        ")\r\n",
        "foreach ($cli in $cliCandidates) {\r\n",
        "  if ([System.IO.File]::Exists($cli)) {\r\n",
        "    & $cli service stop *> $null\r\n",
        "    break\r\n",
        "  }\r\n",
        "}\r\n",
        "\r\n",
        "$normTarget = $targetDir.TrimEnd('\\') + '\\'\r\n",
        "function Get-LockingProcesses {\r\n",
        "  Get-Process -ErrorAction SilentlyContinue | Where-Object {\r\n",
        "    if ($_.Id -eq $PID) { return $false }\r\n",
        "    $p = $_.Path\r\n",
        "    if (-not $p) { return $false }\r\n",
        "    return $p.StartsWith($normTarget, [System.StringComparison]::OrdinalIgnoreCase)\r\n",
        "  }\r\n",
        "}\r\n",
        "\r\n",
        "for ($w = 0; $w -lt 12; $w++) {\r\n",
        "  if (@(Get-LockingProcesses).Count -eq 0) { break }\r\n",
        "  Start-Sleep -Milliseconds 250\r\n",
        "}\r\n",
        "foreach ($proc in @(Get-LockingProcesses)) {\r\n",
        "  Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue\r\n",
        "}\r\n",
        "for ($w = 0; $w -lt 20; $w++) {\r\n",
        "  if (@(Get-LockingProcesses).Count -eq 0) { break }\r\n",
        "  Start-Sleep -Milliseconds 250\r\n",
        "}\r\n",
        "\r\n",
        "[System.IO.Directory]::CreateDirectory($targetDir) | Out-Null\r\n",
        "Get-ChildItem -LiteralPath $targetDir -Recurse -Filter '*.pigu-old.*' -Force -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue\r\n",
        "\r\n",
        "$robocopy = Join-Path $env:SystemRoot 'System32\\robocopy.exe'\r\n",
        "if ([System.IO.File]::Exists($robocopy)) {\r\n",
        "  & $robocopy $srcDir $targetDir /E /IS /IT /IM /R:6 /W:1 /NP /NFL /NDL /NJH /NJS *> $null\r\n",
        "}\r\n",
        "\r\n",
        "function Test-UpdateApplied {\r\n",
        "  $srcExe = Join-Path $srcDir 'Pigu.exe'\r\n",
        "  $dstExe = Join-Path $targetDir 'Pigu.exe'\r\n",
        "  if (-not [System.IO.File]::Exists($dstExe)) { return $false }\r\n",
        "  $srcHash = (Get-FileHash -LiteralPath $srcExe -Algorithm SHA256 -ErrorAction SilentlyContinue).Hash\r\n",
        "  $dstHash = (Get-FileHash -LiteralPath $dstExe -Algorithm SHA256 -ErrorAction SilentlyContinue).Hash\r\n",
        "  if ($srcHash -and $dstHash -and ($srcHash -ne $dstHash)) { return $false }\r\n",
        "  return $true\r\n",
        "}\r\n",
        "\r\n",
        "function Copy-FileResilient([string]$srcFile, [string]$dstFile, [long]$stamp) {\r\n",
        "  $parent = [System.IO.Path]::GetDirectoryName($dstFile)\r\n",
        "  if ($parent -and -not [System.IO.Directory]::Exists($parent)) {\r\n",
        "    [System.IO.Directory]::CreateDirectory($parent) | Out-Null\r\n",
        "  }\r\n",
        "  for ($attempt = 0; $attempt -lt 6; $attempt++) {\r\n",
        "    try {\r\n",
        "      if ([System.IO.File]::Exists($dstFile)) {\r\n",
        "        [System.IO.File]::SetAttributes($dstFile, [System.IO.FileAttributes]::Normal)\r\n",
        "      }\r\n",
        "      [System.IO.File]::Copy($srcFile, $dstFile, $true)\r\n",
        "      return $true\r\n",
        "    } catch {\r\n",
        "      if ([System.IO.File]::Exists($dstFile)) {\r\n",
        "        $oldFile = \"$dstFile.pigu-old.$stamp.$attempt\"\r\n",
        "        try { [System.IO.File]::Move($dstFile, $oldFile) } catch {}\r\n",
        "      }\r\n",
        "      Start-Sleep -Milliseconds 400\r\n",
        "    }\r\n",
        "  }\r\n",
        "  return $false\r\n",
        "}\r\n",
        "\r\n",
        "$ts = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()\r\n",
        "if (-not (Test-UpdateApplied)) {\r\n",
        "  $srcRoot = $srcDir.TrimEnd('\\')\r\n",
        "  foreach ($item in (Get-ChildItem -LiteralPath $srcRoot -Recurse -File -Force -ErrorAction SilentlyContinue)) {\r\n",
        "    $rel = $item.FullName.Substring($srcRoot.Length).TrimStart('\\')\r\n",
        "    $dst = Join-Path $targetDir $rel\r\n",
        "    Copy-FileResilient $item.FullName $dst $ts | Out-Null\r\n",
        "  }\r\n",
        "}\r\n",
        "\r\n",
        "$bundledCli = Join-Path $targetDir 'resources\\pigu.exe'\r\n",
        "if ([System.IO.File]::Exists($bundledCli) -and $userHome) {\r\n",
        "  $piguBinDir = Join-Path $userHome '.pigu\\bin'\r\n",
        "  $ocBinDir = Join-Path $userHome '.opencode\\bin'\r\n",
        "  [System.IO.Directory]::CreateDirectory($piguBinDir) | Out-Null\r\n",
        "  [System.IO.Directory]::CreateDirectory($ocBinDir) | Out-Null\r\n",
        "  Copy-FileResilient $bundledCli (Join-Path $piguBinDir 'pigu.exe') $ts | Out-Null\r\n",
        "  Copy-FileResilient $bundledCli (Join-Path $ocBinDir 'pigu.exe') $ts | Out-Null\r\n",
        "  Copy-FileResilient $bundledCli (Join-Path $ocBinDir 'opencode.exe') $ts | Out-Null\r\n",
        "}\r\n",
        "\r\n",
        "Get-ChildItem -LiteralPath $targetDir -Recurse -Filter '*.pigu-old.*' -Force -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue\r\n",
        "\r\n",
        "if (Test-UpdateApplied) {\r\n",
        "  $finalExe = Join-Path $targetDir 'Pigu.exe'\r\n",
        "  if ($cfg.elevated) {\r\n",
        "    Start-Process -FilePath 'explorer.exe' -ArgumentList @($finalExe)\r\n",
        "  } else {\r\n",
        "    Start-Process -FilePath $finalExe -WorkingDirectory $targetDir\r\n",
        "  }\r\n",
        "  Remove-Item -LiteralPath $stageDir -Recurse -Force -ErrorAction SilentlyContinue\r\n",
        "} else {\r\n",
        "  try {\r\n",
        "    Add-Type -AssemblyName System.Windows.Forms\r\n",
        "    [void][System.Windows.Forms.MessageBox]::Show(([string]$cfg.failureMessage + \"`r`n\" + $targetDir), [string]$cfg.failureTitle, [System.Windows.Forms.MessageBoxButtons]::OK, [System.Windows.Forms.MessageBoxIcon]::Warning)\r\n",
        "  } catch {}\r\n",
        "}\r\n",
    )
}

#[cfg(target_os = "windows")]
async fn stage_windows_update(
    app: &AppHandle,
    exe_path: &Path,
    archive_path: &Path,
    extract_dir: &Path,
    stage_dir: &Path,
    latest_version: &str,
) -> Result<(), String> {
    use std::os::windows::process::CommandExt;

    std::fs::create_dir_all(extract_dir).map_err(|e| format!("创建解压目录失败: {e}"))?;

    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
    let tar_exe = PathBuf::from(system_root).join("System32").join("tar.exe");
    let mut tar_cmd = tokio::process::Command::new(&tar_exe);
    tar_cmd
        .args([
            "-xf",
            &archive_path.display().to_string(),
            "-C",
            &extract_dir.display().to_string(),
        ])
        .creation_flags(0x0800_0000);
    let tar_ok = tokio::time::timeout(Duration::from_secs(120), tar_cmd.output())
        .await
        .ok()
        .and_then(Result::ok)
        .is_some_and(|out| out.status.success());

    if !tar_ok {
        let mut ps_cmd = tokio::process::Command::new("powershell.exe");
        ps_cmd
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "$ProgressPreference = 'SilentlyContinue'; Expand-Archive -LiteralPath $env:PIGU_ZIP -DestinationPath $env:PIGU_DEST -Force",
            ])
            .env("PIGU_ZIP", archive_path)
            .env("PIGU_DEST", extract_dir)
            .creation_flags(0x0800_0000);
        let ps_out = tokio::time::timeout(Duration::from_secs(240), ps_cmd.output())
            .await
            .map_err(|_| "解压 Windows 更新包超时".to_owned())?
            .map_err(|e| format!("执行 PowerShell 解压失败: {e}"))?;
        if !ps_out.status.success() {
            return Err(format!(
                "解压 Windows 更新包失败: {}",
                String::from_utf8_lossy(&ps_out.stderr).trim()
            ));
        }
    }

    let source_dir = if extract_dir.join("Pigu.exe").is_file() {
        extract_dir.to_path_buf()
    } else {
        std::fs::read_dir(extract_dir)
            .map_err(|e| format!("读取解压目录失败: {e}"))?
            .flatten()
            .map(|entry| entry.path())
            .find(|p| p.is_dir() && p.join("Pigu.exe").is_file())
            .ok_or_else(|| "更新包内未找到 Pigu.exe".to_owned())?
    };

    let local_app_data = std::env::var("LOCALAPPDATA").ok();
    let (target_dir, _) =
        resolve_windows_install_dir(exe_path, &std::env::temp_dir(), local_app_data.as_deref());
    let probe_path = target_dir.join(format!(".pigu-write-probe-{}", std::process::id()));
    let needs_elevation = std::fs::create_dir_all(&target_dir)
        .and_then(|()| std::fs::write(&probe_path, b"ok"))
        .map(|()| {
            let _ = std::fs::remove_file(&probe_path);
            false
        })
        .unwrap_or(true);

    let user_home = std::env::var("USERPROFILE").unwrap_or_default();
    let config_path = stage_dir.join("update-config.json");
    let script_path = stage_dir.join("apply-update.ps1");

    let cfg_json = serde_json::to_string_pretty(&json!({
        "appPid": std::process::id(),
        "sourceDir": source_dir.display().to_string(),
        "targetDir": target_dir.display().to_string(),
        "stageDir": stage_dir.display().to_string(),
        "userHome": user_home,
        "expectedVersion": latest_version.trim_start_matches(['v', 'V']),
        "elevated": needs_elevation,
        "failureTitle": "Pigu 更新失败",
        "failureMessage": "无法覆盖写入应用目录，请完全退出 Pigu 并检查目录权限或杀毒软件拦截后手动解压更新：",
    }))
    .map_err(|e| format!("序列化升级配置失败: {e}"))?;
    std::fs::write(&config_path, cfg_json).map_err(|e| format!("写入升级配置失败: {e}"))?;
    std::fs::write(
        &script_path,
        format!("\u{feff}{}", build_windows_apply_script()),
    )
    .map_err(|e| format!("写入升级脚本失败: {e}"))?;

    let mut cmd = std::process::Command::new("powershell.exe");
    if needs_elevation {
        let esc_script = script_path.display().to_string().replace('\'', "''");
        let esc_cfg = config_path.display().to_string().replace('\'', "''");
        cmd.args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &format!(
                "Start-Process -FilePath 'powershell.exe' -Verb RunAs -WindowStyle Hidden -ArgumentList @('-NoProfile','-NonInteractive','-WindowStyle','Hidden','-ExecutionPolicy','Bypass','-File','{esc_script}','{esc_cfg}')"
            ),
        ]);
    } else {
        cmd.args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            &script_path.display().to_string(),
            &config_path.display().to_string(),
        ]);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x0800_0008);
    cmd.spawn()
        .map_err(|e| format!("启动后台替换脚本失败: {e}"))?;

    info!(
        target = %target_dir.display(),
        "staged Windows in-place self-update; exiting to complete swap and relaunch"
    );

    let app_handle = app.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(180)).await;
        app_handle.exit(0);
    });
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
async fn stage_linux_update(
    app: &AppHandle,
    archive_path: &Path,
    extract_dir: &Path,
    stage_dir: &Path,
) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;

    std::fs::create_dir_all(extract_dir).map_err(|e| format!("创建解压目录失败: {e}"))?;
    let tar_out = tokio::time::timeout(
        Duration::from_secs(120),
        tokio::process::Command::new("tar")
            .args([
                "-xzf",
                &archive_path.display().to_string(),
                "-C",
                &extract_dir.display().to_string(),
            ])
            .output(),
    )
    .await
    .map_err(|_| "解压更新包超时".to_owned())?
    .map_err(|e| format!("执行 tar 解压失败: {e}"))?;

    if !tar_out.status.success() {
        return Err(format!(
            "解压更新包失败: {}",
            String::from_utf8_lossy(&tar_out.stderr).trim()
        ));
    }

    let found = [
        extract_dir.join("pigu"),
        extract_dir.join("bin").join("pigu"),
        extract_dir.join("opencode"),
    ]
    .into_iter()
    .find(|p| p.is_file())
    .ok_or_else(|| "更新包内未找到 pigu 可执行文件".to_owned())?;

    let home = std::env::var("HOME").map_err(|_| "HOME 环境变量缺失".to_owned())?;
    let bin_dir = PathBuf::from(&home).join(".pigu").join("bin");
    std::fs::create_dir_all(&bin_dir).map_err(|e| format!("创建安装目录失败: {e}"))?;
    let target_bin = bin_dir.join("pigu");
    let temp_bin = bin_dir.join(format!(".pigu.tmp.{}", std::process::id()));
    std::fs::copy(&found, &temp_bin).map_err(|e| format!("复制新版本二进制失败: {e}"))?;
    std::fs::set_permissions(&temp_bin, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("设置执行权限失败: {e}"))?;
    std::fs::rename(&temp_bin, &target_bin).map_err(|e| format!("替换二进制失败: {e}"))?;
    let _ = std::fs::remove_dir_all(stage_dir);
    crate::shutdown_all_async(app).await;
    app.restart();
}

pub(crate) async fn detect_system_http_proxy() -> Option<String> {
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

pub(crate) fn build_http_client(
    proxy_url: Option<&str>,
    timeout: Duration,
) -> Option<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(DOWNLOAD_CONNECT_TIMEOUT)
        .timeout(timeout)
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
    } else {
        builder = builder.no_proxy();
    }
    builder.build().ok()
}

async fn fetch_download_with_proxy_fallback(
    download_url: &str,
    proxy_url: Option<&str>,
) -> Result<reqwest::Response, String> {
    if let Some(proxy) = proxy_url
        && let Some(client) = build_http_client(Some(proxy), DOWNLOAD_TIMEOUT)
        && let Ok(res) = client.get(download_url).send().await
        && res.status().is_success()
    {
        return Ok(res);
    }

    let direct = build_http_client(None, DOWNLOAD_TIMEOUT)
        .ok_or_else(|| "无法初始化下载客户端".to_owned())?;
    direct
        .get(download_url)
        .send()
        .await
        .map_err(|e| format!("下载更新包网络失败: {e}"))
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
    let client = build_http_client(proxy.as_deref(), PROBE_TIMEOUT)
        .or_else(|| build_http_client(None, PROBE_TIMEOUT));
    let Some(client) = client else {
        return offline(None, None);
    };

    let latest_url = format!("{REPO_BASE}/releases/latest");
    let (active_client, latest_res) = match client.head(&latest_url).send().await {
        Ok(res) if res.status().is_success() => (client, res),
        _ => {
            if proxy.is_some()
                && let Some(direct) = build_http_client(None, PROBE_TIMEOUT)
                && let Ok(res) = direct.head(&latest_url).send().await
                && res.status().is_success()
            {
                (direct, res)
            } else {
                return offline(None, None);
            }
        }
    };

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
    let asset_res = match active_client
        .get(&asset_url)
        .header(reqwest::header::RANGE, "bytes=0-0")
        .send()
        .await
    {
        Ok(res) if matches!(res.status().as_u16(), 200 | 206) => res,
        _ => {
            if proxy.is_some()
                && let Some(direct) = build_http_client(None, PROBE_TIMEOUT)
                && let Ok(res) = direct
                    .get(&asset_url)
                    .header(reqwest::header::RANGE, "bytes=0-0")
                    .send()
                    .await
                && matches!(res.status().as_u16(), 200 | 206)
            {
                res
            } else {
                return offline(Some(latest_version), Some(raw_tag));
            }
        }
    };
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
    fn resolves_macos_app_bundle_and_rejects_raw_dev_binary() {
        assert_eq!(
            resolve_mac_app_bundle_path(Path::new("/Applications/Pigu.app/Contents/MacOS/Pigu")),
            Some(PathBuf::from("/Applications/Pigu.app"))
        );
        assert_eq!(
            resolve_mac_app_bundle_path(Path::new(
                "/Users/al/Applications/Pigu.app/Contents/MacOS/Pigu"
            )),
            Some(PathBuf::from("/Users/al/Applications/Pigu.app"))
        );
        assert_eq!(
            resolve_mac_app_bundle_path(Path::new("/Volumes/AntL/target/debug/Pigu")),
            None
        );
    }

    #[test]
    fn resolves_windows_install_dir_and_relocates_temp_portable_runs() {
        let (dir, relocated) = resolve_windows_install_dir(
            Path::new(r"C:\Users\al\AppData\Local\Temp\pigu-unzip\Pigu.exe"),
            Path::new(r"C:\Users\al\AppData\Local\Temp"),
            Some(r"C:\Users\al\AppData\Local"),
        );
        assert!(relocated);
        assert_eq!(dir, PathBuf::from(r"C:\Users\al\AppData\Local\Pigu"));

        let (kept, relocated2) = resolve_windows_install_dir(
            Path::new(r"D:\Apps\Pigu\Pigu.exe"),
            Path::new(r"C:\Users\al\AppData\Local\Temp"),
            Some(r"C:\Users\al\AppData\Local"),
        );
        assert!(!relocated2);
        assert_eq!(kept, PathBuf::from(r"D:\Apps\Pigu"));
    }

    #[test]
    fn macos_and_windows_apply_scripts_cover_pigu_cli_and_relaunch() {
        let mac = build_macos_apply_script();
        assert!(mac.contains("Contents/Resources/pigu"));
        assert!(mac.contains("xattr -cr"));
        assert!(mac.contains("open -n"));

        let win = build_windows_apply_script();
        assert!(win.contains(r"resources\pigu.exe"));
        assert!(win.contains("Get-FileHash"));
        assert!(win.contains("Start-Process"));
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
