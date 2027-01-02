//! Built-in `shell` tool with permission gating, timeout enforcement, output cap, and cancellation.

use std::fmt::Write as _;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::process::Command;

use crate::error::{ToolError, ToolResult};
use crate::traits::{Tool, ToolContext, ToolOutput, opt_str, req_str};

const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const MAX_OUTPUT_BYTES: usize = 64 * 1024;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Built-in `shell` command runner.
pub struct ShellTool;

#[async_trait]
impl Tool for ShellTool {
    fn name(&self) -> &'static str {
        "shell"
    }

    fn description(&self) -> &'static str {
        "Execute a shell command in the workspace directory (or optional `cwd`) and return combined stdout/stderr plus exit code."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "Shell command line to run" },
                "cwd": { "type": "string", "description": "Optional working directory override" },
                "timeout_ms": { "type": "integer", "minimum": 1000, "maximum": 600_000, "description": "Timeout in milliseconds (default 120000)" }
            },
            "required": ["command"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let command = req_str(&input, "command")?.trim().to_owned();
        if command.is_empty() {
            return Err(ToolError::InvalidInput(
                "command cannot be empty".to_owned(),
            ));
        }
        let cwd = opt_str(&input, "cwd").map_or_else(|| ctx.cwd.clone(), |p| ctx.resolve_path(p));
        let timeout_ms = input
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .clamp(1_000, 600_000);

        ctx.require_permission(
            "shell",
            vec![command.clone()],
            vec![command.clone()],
            Some(json!({ "command": command, "cwd": cwd.display().to_string() })),
        )
        .await?;

        #[cfg(windows)]
        let mut cmd = {
            let mut c = Command::new("cmd");
            c.args(["/C", &command]);
            c.creation_flags(CREATE_NO_WINDOW);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = Command::new("sh");
            c.args(["-lc", &command]);
            #[cfg(unix)]
            c.process_group(0);
            c
        };

        cmd.current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| {
            ToolError::Execution(format!("failed to spawn shell for `{command}`: {e}"))
        })?;
        let mut stdout_opt = child.stdout.take();
        let mut stderr_opt = child.stderr.take();
        let stdout_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(mut reader) = stdout_opt.take() {
                use tokio::io::AsyncReadExt;
                let _ = reader.read_to_end(&mut buf).await;
            }
            buf
        });
        let stderr_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(mut reader) = stderr_opt.take() {
                use tokio::io::AsyncReadExt;
                let _ = reader.read_to_end(&mut buf).await;
            }
            buf
        });

        let status = tokio::select! {
            () = ctx.cancel.cancelled() => {
                kill_shell_process_tree(&mut child).await;
                return Err(ToolError::Cancelled);
            }
            res = tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait()) => {
                match res {
                    Ok(Ok(st)) => st,
                    Ok(Err(e)) => return Err(ToolError::Execution(format!("shell io error: {e}"))),
                    Err(_) => {
                        kill_shell_process_tree(&mut child).await;
                        return Err(ToolError::Execution(format!("command timed out after {timeout_ms}ms")));
                    }
                }
            }
        };
        let stdout_bytes = stdout_task.await.unwrap_or_default();
        let stderr_bytes = stderr_task.await.unwrap_or_default();

        let exit_code = status.code().unwrap_or(-1);
        let mut combined = String::new();
        if !stdout_bytes.is_empty() {
            combined.push_str(&String::from_utf8_lossy(&stdout_bytes));
        }
        if !stderr_bytes.is_empty() {
            if !combined.is_empty() && !combined.ends_with('\n') {
                combined.push('\n');
            }
            combined.push_str(&String::from_utf8_lossy(&stderr_bytes));
        }

        let truncated = combined.len() > MAX_OUTPUT_BYTES;
        if truncated {
            let mut boundary = MAX_OUTPUT_BYTES;
            while !combined.is_char_boundary(boundary) && boundary > 0 {
                boundary -= 1;
            }
            combined.truncate(boundary);
            combined.push_str("\n... [output truncated]");
        }
        if combined.trim().is_empty() {
            combined = format!("(no output; exit code {exit_code})");
        } else {
            let _ = write!(combined, "\n[exit code: {exit_code}]");
        }

        Ok(ToolOutput::text_with_meta(
            combined,
            json!({
                "exit": exit_code,
                "exitCode": exit_code,
                "truncated": truncated,
                "cwd": cwd.display().to_string(),
            }),
        ))
    }
}

async fn kill_shell_process_tree(child: &mut tokio::process::Child) {
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        let mut killer = Command::new("taskkill");
        killer
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        let _ = killer.status().await;
    }
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        let mut killer = Command::new("kill");
        killer
            .args(["-KILL", &format!("-{pid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _ = killer.status().await;
    }
    let _ = child.kill().await;
}
