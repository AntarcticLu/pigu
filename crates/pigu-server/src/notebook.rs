//! Persistent stateful Python execution kernels for Jupyter (`.ipynb`) notebooks.
//!
//! Spawns a lightweight stdlib-only Python worker (`notebook_worker.py`) per `(directory, notebook_path)`
//! so variables, imports, and matplotlib figures persist across cells without requiring `jupyter` or
//! `ipykernel` to be installed.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use pigu_pty::fs::canonicalize_clean;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex as AsyncMutex;

use crate::error::ApiError;

const WORKER_SCRIPT: &str = include_str!("notebook_worker.py");
const KERNEL_STARTUP_TIMEOUT_SECS: u64 = 15;

/// Discovered Python interpreter usable as a notebook kernel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PythonInterpreter {
    /// Executable path to the Python binary.
    pub path: String,
    /// Human-readable display label (e.g. `.venv (Python 3.12.3)`).
    pub label: String,
    /// Detected Python version string (e.g. `3.12.3`).
    pub version: String,
    /// Environment source (`venv`, `conda`, `system`).
    pub source: String,
}

/// Runtime status snapshot for a single notebook kernel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotebookKernelStatus {
    /// Current lifecycle state (`stopped`, `idle`, `busy`).
    pub status: String,
    /// Executable path currently attached to this notebook, if started.
    pub python_path: Option<String>,
    /// Python version reported by the running kernel, if started.
    pub python_version: Option<String>,
    /// Latest cell execution count.
    pub execution_count: u64,
}

/// Result returned by executing one notebook code cell.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotebookExecuteResult {
    /// Execution status (`ok` or `error`).
    pub status: String,
    /// Monotonically increasing execution counter for this kernel session.
    pub execution_count: u64,
    /// Standard `nbformat` v4 output objects (`stream`, `display_data`, `execute_result`, `error`).
    pub outputs: Vec<Value>,
    /// Wall-clock execution duration in milliseconds.
    pub duration_ms: u64,
    /// Python executable that ran the cell.
    pub python_path: String,
}

/// Manages active per-notebook persistent Python worker processes.
#[derive(Clone, Default)]
pub struct NotebookKernelManager {
    kernels: Arc<Mutex<HashMap<KernelKey, Arc<KernelHandle>>>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct KernelKey {
    directory: String,
    notebook_path: String,
}

struct KernelHandle {
    python_path: String,
    python_version: Arc<Mutex<Option<String>>>,
    pid: Arc<AtomicU32>,
    busy: Arc<AtomicBool>,
    execution_count: Arc<AtomicU64>,
    process: AsyncMutex<Option<KernelProcess>>,
}

struct KernelProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl NotebookKernelManager {
    /// Creates an empty kernel manager.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the status of the kernel bound to `(directory, notebook_path)`.
    #[must_use]
    pub fn status(&self, directory: &Path, notebook_path: &str) -> NotebookKernelStatus {
        let key = make_key(directory, notebook_path);
        let handle = self
            .kernels
            .lock()
            .ok()
            .and_then(|guard| guard.get(&key).cloned());
        let Some(handle) = handle else {
            return NotebookKernelStatus {
                status: "stopped".into(),
                python_path: None,
                python_version: None,
                execution_count: 0,
            };
        };
        let status = if handle.busy.load(Ordering::Relaxed) {
            "busy"
        } else if handle.pid.load(Ordering::Relaxed) > 0 {
            "idle"
        } else {
            "stopped"
        };
        let python_version = handle.python_version.lock().ok().and_then(|v| v.clone());
        NotebookKernelStatus {
            status: status.into(),
            python_path: Some(handle.python_path.clone()),
            python_version,
            execution_count: handle.execution_count.load(Ordering::Relaxed),
        }
    }

    /// Executes one code cell against the persistent kernel for `(directory, notebook_path)`.
    /// Spawns a new kernel automatically on first run (or if a different `python_path` is chosen).
    pub async fn execute(
        &self,
        directory: &Path,
        notebook_path: &str,
        code: &str,
        requested_python: Option<&str>,
    ) -> Result<NotebookExecuteResult, ApiError> {
        let started = Instant::now();
        let key = make_key(directory, notebook_path);
        let work_dir = resolve_notebook_cwd(directory, notebook_path);

        let handle = self
            .get_or_create_handle(&key, directory, requested_python)
            .await?;

        let mut proc_guard = handle.process.lock().await;
        if proc_guard.is_none() {
            let spawned = spawn_worker(&handle.python_path, &work_dir).await?;
            handle.pid.store(spawned.pid, Ordering::SeqCst);
            if let Ok(mut ver) = handle.python_version.lock() {
                *ver = spawned.version;
            }
            *proc_guard = Some(spawned.process);
        }

        handle.busy.store(true, Ordering::SeqCst);
        let outcome = run_cell_on_process(proc_guard.as_mut(), code).await;
        handle.busy.store(false, Ordering::SeqCst);

        match outcome {
            Ok(resp) => {
                handle
                    .execution_count
                    .store(resp.execution_count, Ordering::SeqCst);
                Ok(NotebookExecuteResult {
                    status: resp.status,
                    execution_count: resp.execution_count,
                    outputs: resp.outputs,
                    duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    python_path: handle.python_path.clone(),
                })
            }
            Err(err) => {
                // Worker exited or broke protocol; drop it so the next run spawns cleanly.
                if let Some(mut dead) = proc_guard.take() {
                    let _ = dead.child.kill().await;
                }
                handle.pid.store(0, Ordering::SeqCst);
                Err(err)
            }
        }
    }

    /// Sends an interrupt signal (`SIGINT` on Unix) to a running notebook kernel without blocking
    /// on the active execution lock.
    #[must_use]
    pub fn interrupt(&self, directory: &Path, notebook_path: &str) -> bool {
        let key = make_key(directory, notebook_path);
        let pid = self
            .kernels
            .lock()
            .ok()
            .and_then(|guard| guard.get(&key).map(|h| h.pid.load(Ordering::SeqCst)))
            .unwrap_or(0);
        if pid == 0 {
            return false;
        }
        send_interrupt_to_pid(pid)
    }

    /// Restarts the kernel for `(directory, notebook_path)`, clearing all in-memory Python state.
    pub async fn restart(
        &self,
        directory: &Path,
        notebook_path: &str,
        requested_python: Option<&str>,
    ) -> Result<NotebookKernelStatus, ApiError> {
        let key = make_key(directory, notebook_path);
        let previous = self
            .kernels
            .lock()
            .ok()
            .and_then(|mut guard| guard.remove(&key));
        let fallback_python = previous.as_ref().map(|h| h.python_path.clone());
        if let Some(old) = previous {
            shutdown_handle(old).await;
        }

        let chosen = requested_python
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or(fallback_python);
        let python_path = resolve_python_path(directory, chosen.as_deref()).await?;
        let work_dir = resolve_notebook_cwd(directory, notebook_path);
        let spawned = spawn_worker(&python_path, &work_dir).await?;
        let version = spawned.version.clone();

        let handle = Arc::new(KernelHandle {
            python_path: python_path.clone(),
            python_version: Arc::new(Mutex::new(version.clone())),
            pid: Arc::new(AtomicU32::new(spawned.pid)),
            busy: Arc::new(AtomicBool::new(false)),
            execution_count: Arc::new(AtomicU64::new(0)),
            process: AsyncMutex::new(Some(spawned.process)),
        });
        if let Ok(mut guard) = self.kernels.lock() {
            guard.insert(key, handle);
        }

        Ok(NotebookKernelStatus {
            status: "idle".into(),
            python_path: Some(python_path),
            python_version: version,
            execution_count: 0,
        })
    }

    /// Shuts down and removes the kernel for `(directory, notebook_path)`.
    pub async fn shutdown_kernel(&self, directory: &Path, notebook_path: &str) {
        let key = make_key(directory, notebook_path);
        let removed = self
            .kernels
            .lock()
            .ok()
            .and_then(|mut guard| guard.remove(&key));
        if let Some(handle) = removed {
            shutdown_handle(handle).await;
        }
    }

    /// Synchronously signals all running Python worker processes to exit during server shutdown.
    pub fn shutdown_all(&self) {
        let handles: Vec<Arc<KernelHandle>> = self
            .kernels
            .lock()
            .ok()
            .map(|mut guard| guard.drain().map(|(_, h)| h).collect())
            .unwrap_or_default();
        for handle in handles {
            let pid = handle.pid.swap(0, Ordering::SeqCst);
            if pid > 0 {
                terminate_pid_best_effort(pid);
            }
        }
    }

    async fn get_or_create_handle(
        &self,
        key: &KernelKey,
        directory: &Path,
        requested_python: Option<&str>,
    ) -> Result<Arc<KernelHandle>, ApiError> {
        let normalized_req = requested_python.map(str::trim).filter(|s| !s.is_empty());

        let existing = self
            .kernels
            .lock()
            .ok()
            .and_then(|guard| guard.get(key).cloned());
        if let Some(handle) = existing {
            let matches_python = normalized_req.is_none_or(|req| req == handle.python_path);
            if matches_python {
                return Ok(handle);
            }
            if let Ok(mut guard) = self.kernels.lock() {
                guard.remove(key);
            }
            shutdown_handle(handle).await;
        }

        let python_path = resolve_python_path(directory, normalized_req).await?;
        let created = Arc::new(KernelHandle {
            python_path,
            python_version: Arc::new(Mutex::new(None)),
            pid: Arc::new(AtomicU32::new(0)),
            busy: Arc::new(AtomicBool::new(false)),
            execution_count: Arc::new(AtomicU64::new(0)),
            process: AsyncMutex::new(None),
        });
        if let Ok(mut guard) = self.kernels.lock() {
            let entry = guard.entry(key.clone()).or_insert_with(|| created.clone());
            return Ok(entry.clone());
        }
        Ok(created)
    }
}

/// Discovers local Python interpreters suitable for executing notebooks inside `directory`.
#[must_use]
pub fn discover_python_interpreters(directory: &Path) -> Vec<PythonInterpreter> {
    let mut candidates: Vec<(PathBuf, &str, String)> = Vec::new();

    // 1. Project-local virtual environments take highest priority.
    for venv_dir in [".venv", "venv", ".env"] {
        let base = directory.join(venv_dir);
        for rel in ["bin/python", "bin/python3", "Scripts/python.exe"] {
            let candidate = base.join(rel);
            if candidate.is_file() {
                candidates.push((candidate, "venv", venv_dir.to_owned()));
                break;
            }
        }
    }

    // 2. Active VIRTUAL_ENV / CONDA_PREFIX environment variables.
    if let Some(venv) = std::env::var_os("VIRTUAL_ENV").filter(|v| !v.is_empty()) {
        let base = PathBuf::from(venv);
        let name = base
            .file_name()
            .map_or_else(|| "venv".to_owned(), |n| n.to_string_lossy().into_owned());
        for rel in ["bin/python", "Scripts/python.exe"] {
            let candidate = base.join(rel);
            if candidate.is_file() {
                candidates.push((candidate, "venv", name));
                break;
            }
        }
    }
    if let Some(conda) = std::env::var_os("CONDA_PREFIX").filter(|v| !v.is_empty()) {
        let base = PathBuf::from(conda);
        let name = base
            .file_name()
            .map_or_else(|| "conda".to_owned(), |n| n.to_string_lossy().into_owned());
        for rel in ["bin/python", "python.exe"] {
            let candidate = base.join(rel);
            if candidate.is_file() {
                candidates.push((candidate, "conda", format!("conda:{name}")));
                break;
            }
        }
    }

    // 3. System PATH python3 / python executables.
    if let Some(path_env) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_env) {
            for bin in ["python3", "python", "python.exe"] {
                let candidate = dir.join(bin);
                if candidate.is_file() {
                    candidates.push((candidate, "system", bin.to_owned()));
                }
            }
        }
    }

    let mut seen_real = HashSet::new();
    let mut out = Vec::new();
    for (candidate, source, prefix) in candidates {
        let canonical = canonicalize_clean(&candidate).unwrap_or_else(|_| candidate.clone());
        if !seen_real.insert(canonical.clone()) {
            continue;
        }
        let Some(version) = probe_python_version(&candidate) else {
            continue;
        };
        let label = if source == "system" {
            format!("Python {version} ({prefix})")
        } else {
            format!("{prefix} (Python {version})")
        };
        out.push(PythonInterpreter {
            path: candidate.display().to_string(),
            label,
            version,
            source: source.to_owned(),
        });
        if out.len() >= 8 {
            break;
        }
    }
    out
}

fn probe_python_version(python: &Path) -> Option<String> {
    let output = std::process::Command::new(python)
        .args([
            "-c",
            "import sys; print('.'.join(map(str, sys.version_info[:3])))",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if version.is_empty() {
        None
    } else {
        Some(version)
    }
}

struct SpawnedWorker {
    process: KernelProcess,
    pid: u32,
    version: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WorkerReadyBanner {
    #[serde(default)]
    ready: bool,
    #[serde(default)]
    version: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WorkerExecuteResponse {
    status: String,
    execution_count: u64,
    #[serde(default)]
    outputs: Vec<Value>,
}

async fn spawn_worker(python_path: &str, work_dir: &Path) -> Result<SpawnedWorker, ApiError> {
    let mut cmd = Command::new(python_path);
    cmd.args(["-u", "-c", WORKER_SCRIPT])
        .current_dir(work_dir)
        .env("PYTHONUNBUFFERED", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .env("MPLBACKEND", "Agg")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let mut child = cmd.spawn().map_err(|err| {
        ApiError::unavailable(
            "notebook-kernel",
            format!("Failed to launch Python kernel ({python_path}): {err}"),
        )
    })?;

    let pid = child.id().unwrap_or(0);
    let Some(stdin) = child.stdin.take() else {
        let _ = child.kill().await;
        return Err(ApiError::unavailable(
            "notebook-kernel",
            "Python kernel stdin unavailable",
        ));
    };
    let Some(stdout_pipe) = child.stdout.take() else {
        let _ = child.kill().await;
        return Err(ApiError::unavailable(
            "notebook-kernel",
            "Python kernel stdout unavailable",
        ));
    };
    let mut stdout = BufReader::new(stdout_pipe);
    let mut banner_line = String::new();
    let read_result = tokio::time::timeout(
        std::time::Duration::from_secs(KERNEL_STARTUP_TIMEOUT_SECS),
        stdout.read_line(&mut banner_line),
    )
    .await;
    match read_result {
        Ok(Ok(n)) if n > 0 => {
            let banner: WorkerReadyBanner =
                serde_json::from_str(banner_line.trim()).map_err(|e| {
                    ApiError::unavailable(
                        "notebook-kernel",
                        format!("Invalid Python kernel handshake: {e}"),
                    )
                })?;
            if !banner.ready {
                let _ = child.kill().await;
                return Err(ApiError::unavailable(
                    "notebook-kernel",
                    "Python kernel failed to initialize",
                ));
            }
            Ok(SpawnedWorker {
                process: KernelProcess {
                    child,
                    stdin,
                    stdout,
                },
                pid,
                version: banner.version,
            })
        }
        Ok(Ok(_)) => {
            let _ = child.kill().await;
            Err(ApiError::unavailable(
                "notebook-kernel",
                "Python kernel exited before ready banner",
            ))
        }
        Ok(Err(err)) => {
            let _ = child.kill().await;
            Err(ApiError::unavailable(
                "notebook-kernel",
                format!("Failed reading Python kernel handshake: {err}"),
            ))
        }
        Err(_) => {
            let _ = child.kill().await;
            Err(ApiError::unavailable(
                "notebook-kernel",
                "Timed out waiting for Python kernel startup",
            ))
        }
    }
}

async fn run_cell_on_process(
    process: Option<&mut KernelProcess>,
    code: &str,
) -> Result<WorkerExecuteResponse, ApiError> {
    let Some(proc) = process else {
        return Err(ApiError::unavailable(
            "notebook-kernel",
            "Notebook kernel is not running",
        ));
    };

    let req = serde_json::json!({ "op": "execute", "code": code });
    let mut line = serde_json::to_string(&req).map_err(|err| {
        ApiError::invalid_request(format!("Failed to serialize execute request: {err}"), None)
    })?;
    line.push('\n');

    proc.stdin.write_all(line.as_bytes()).await.map_err(|err| {
        ApiError::unavailable(
            "notebook-kernel",
            format!("Failed sending code to kernel: {err}"),
        )
    })?;
    proc.stdin.flush().await.map_err(|err| {
        ApiError::unavailable(
            "notebook-kernel",
            format!("Failed flushing kernel stdin: {err}"),
        )
    })?;

    let mut resp_line = String::new();
    let bytes = proc.stdout.read_line(&mut resp_line).await.map_err(|err| {
        ApiError::unavailable(
            "notebook-kernel",
            format!("Failed reading kernel response: {err}"),
        )
    })?;
    if bytes == 0 {
        return Err(ApiError::unavailable(
            "notebook-kernel",
            "Python kernel process exited unexpectedly",
        ));
    }

    serde_json::from_str(resp_line.trim()).map_err(|err| {
        ApiError::unavailable(
            "notebook-kernel",
            format!("Malformed response from Python kernel: {err}"),
        )
    })
}

async fn shutdown_handle(handle: Arc<KernelHandle>) {
    let pid = handle.pid.swap(0, Ordering::SeqCst);
    if pid > 0 {
        terminate_pid_best_effort(pid);
    }
    let mut guard = handle.process.lock().await;
    if let Some(mut proc) = guard.take() {
        let _ = proc.child.kill().await;
    }
}

async fn resolve_python_path(
    directory: &Path,
    requested: Option<&str>,
) -> Result<String, ApiError> {
    if let Some(raw) = requested {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_owned());
        }
    }
    let dir = directory.to_path_buf();
    let discovered = tokio::task::spawn_blocking(move || discover_python_interpreters(&dir))
        .await
        .map_err(|err| ApiError::unavailable("notebook-kernel", err.to_string()))?;
    discovered
        .into_iter()
        .next()
        .map(|item| item.path)
        .ok_or_else(|| {
            ApiError::unavailable(
                "notebook-kernel",
                "No Python 3 interpreter found in workspace venv or PATH",
            )
        })
}

fn make_key(directory: &Path, notebook_path: &str) -> KernelKey {
    let canonical_dir = canonicalize_clean(directory)
        .unwrap_or_else(|_| directory.to_path_buf())
        .display()
        .to_string();
    let norm_path = notebook_path
        .trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_owned();
    KernelKey {
        directory: canonical_dir,
        notebook_path: norm_path,
    }
}

fn resolve_notebook_cwd(directory: &Path, notebook_path: &str) -> PathBuf {
    let root = canonicalize_clean(directory).unwrap_or_else(|_| directory.to_path_buf());
    let candidate = root.join(notebook_path.trim());
    if let Some(parent) = candidate.parent()
        && parent.is_dir()
    {
        return parent.to_path_buf();
    }
    root
}

fn send_interrupt_to_pid(pid: u32) -> bool {
    #[cfg(unix)]
    {
        std::process::Command::new("/bin/kill")
            .args(["-INT", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }
    #[cfg(windows)]
    {
        terminate_pid_best_effort(pid);
        true
    }
}

fn terminate_pid_best_effort(pid: u32) {
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("/bin/kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[tokio::test]
    async fn kernel_executes_persistent_cells_rich_outputs_errors_and_restarts() {
        let dir = TempDir::new().unwrap();
        let interpreters = discover_python_interpreters(dir.path());
        if interpreters.is_empty() {
            return;
        }
        let manager = NotebookKernelManager::new();

        // 1. Define variable and print stdout.
        let r1 = manager
            .execute(
                dir.path(),
                "analysis.ipynb",
                "x = 40\nprint('hello notebook')",
                None,
            )
            .await
            .unwrap();
        assert_eq!(r1.status, "ok");
        assert_eq!(r1.execution_count, 1);
        assert_eq!(r1.outputs.len(), 1);
        assert_eq!(r1.outputs[0]["output_type"], "stream");
        assert_eq!(r1.outputs[0]["name"], "stdout");

        // 2. Variable persists across cells and last expression emits execute_result.
        let r2 = manager
            .execute(dir.path(), "analysis.ipynb", "x + 2", None)
            .await
            .unwrap();
        assert_eq!(r2.status, "ok");
        assert_eq!(r2.execution_count, 2);
        assert_eq!(r2.outputs[0]["output_type"], "execute_result");
        assert_eq!(r2.outputs[0]["data"]["text/plain"], "42");

        // 3. Rich HTML representation (_repr_html_) is preserved automatically.
        let r3 = manager
            .execute(
                dir.path(),
                "analysis.ipynb",
                "class Box:\n    def _repr_html_(self):\n        return '<b>ok</b>'\nBox()",
                None,
            )
            .await
            .unwrap();
        assert_eq!(r3.status, "ok");
        assert_eq!(r3.outputs[0]["data"]["text/html"], "<b>ok</b>");

        // 4. Runtime exceptions return nbformat error output without killing the kernel.
        let r4 = manager
            .execute(dir.path(), "analysis.ipynb", "1 / 0", None)
            .await
            .unwrap();
        assert_eq!(r4.status, "error");
        assert_eq!(r4.outputs[0]["output_type"], "error");
        assert_eq!(r4.outputs[0]["ename"], "ZeroDivisionError");

        // 5. Restart resets namespace and execution count.
        let status = manager
            .restart(dir.path(), "analysis.ipynb", None)
            .await
            .unwrap();
        assert_eq!(status.status, "idle");
        assert_eq!(status.execution_count, 0);

        let r5 = manager
            .execute(dir.path(), "analysis.ipynb", "x", None)
            .await
            .unwrap();
        assert_eq!(r5.status, "error");
        assert_eq!(r5.outputs[0]["ename"], "NameError");

        manager.shutdown_kernel(dir.path(), "analysis.ipynb").await;
    }
}
