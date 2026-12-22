//! PTY and Persistent PTY wire schemas.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// Lifecycle state of a PTY session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PtyStatus {
    /// Shell process is currently alive.
    Running,
    /// Shell process has exited and awaits removal.
    Exited,
}

/// Terminal viewport dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtySize {
    /// Column count.
    pub cols: u16,
    /// Row count.
    pub rows: u16,
}

/// Location-scoped PTY descriptor (`GET/POST /api/pty`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtyInfo {
    /// Unique PTY identifier (`pty_<ulid/hex>`).
    pub id: String,
    /// Display title.
    pub title: String,
    /// Executable command path.
    pub command: String,
    /// Command arguments.
    pub args: Vec<String>,
    /// Working directory.
    pub cwd: String,
    /// Running or exited state.
    pub status: PtyStatus,
    /// OS process ID (0 if unavailable).
    pub pid: u32,
    /// Process exit code once exited.
    #[serde(rename = "exitCode", skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<u32>,
}

/// Request payload for `POST /api/pty`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PtyCreateInput {
    /// Optional explicit shell executable.
    #[serde(default)]
    pub command: Option<String>,
    /// Optional command arguments.
    #[serde(default)]
    pub args: Option<Vec<String>>,
    /// Optional working directory override.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Optional display title.
    #[serde(default)]
    pub title: Option<String>,
    /// Optional additional environment variables.
    #[serde(default)]
    pub env: Option<HashMap<String, String>>,
}

/// Request payload for `PUT /api/pty/{ptyID}`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PtyUpdateInput {
    /// Optional updated title.
    #[serde(default)]
    pub title: Option<String>,
    /// Optional viewport resize.
    #[serde(default)]
    pub size: Option<PtySize>,
}

/// Single-use WebSocket ticket returned by `connect-token` endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtyConnectToken {
    /// Opaque one-time ticket string.
    pub ticket: String,
    /// Ticket validity duration in seconds.
    pub expires_in: u32,
}

/// Byte offset bounds retained in a persistent PTY output ring buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistentPtyOutputRange {
    /// Oldest retained byte offset.
    pub head: u64,
    /// Current latest byte offset.
    pub tail: u64,
}

/// Session-scoped persistent PTY descriptor (`/api/experimental/persistent-pty/*`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistentPtyInfo {
    /// Unique PTY identifier (`pty_...`).
    pub id: String,
    /// Active display title (user override or default/shell title).
    pub title: String,
    /// Executable command path.
    pub command: String,
    /// Command arguments.
    pub args: Vec<String>,
    /// Working directory.
    pub cwd: String,
    /// Running or exited state.
    pub status: PtyStatus,
    /// OS process ID.
    pub pid: u32,
    /// Exit code once exited.
    #[serde(rename = "exitCode", skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<u32>,
    /// Owning Pigu session ID.
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// Explicit user-assigned title, or `null` when unset.
    #[serde(rename = "userTitle")]
    pub user_title: Option<String>,
    /// Active foreground child process name, or `null`.
    #[serde(rename = "foregroundProcess")]
    pub foreground_process: Option<String>,
    /// Current terminal viewport size.
    pub size: PtySize,
    /// Output byte range retained in memory.
    pub output: PersistentPtyOutputRange,
}

/// Request payload for `POST /api/experimental/session/{sessionID}/terminal`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PersistentPtyCreateInput {
    /// Optional explicit shell executable.
    #[serde(default)]
    pub command: Option<String>,
    /// Command arguments.
    #[serde(default)]
    pub args: Vec<String>,
    /// Optional working directory.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Initial terminal title.
    #[serde(default)]
    pub title: String,
    /// Additional environment variables.
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// Optional initial terminal size.
    #[serde(default)]
    pub size: Option<PtySize>,
}

/// Tri-state title patch distinguishing omitted field, explicit `null` clear, and new title string.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub enum TitlePatch {
    /// Leave the existing title unchanged (field absent in JSON).
    #[default]
    Unchanged,
    /// Clear the user title (`"title": null` in JSON).
    Clear,
    /// Set a new user title (`"title": "..."` in JSON).
    Set(String),
}

/// Request payload for `PUT /api/experimental/persistent-pty/{ptyID}`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PersistentPtyUpdateInput {
    /// Optional attachment ID requesting resize.
    #[serde(rename = "attachmentID", default)]
    pub attachment_id: Option<String>,
    /// Optional new viewport size.
    #[serde(default)]
    pub size: Option<PtySize>,
    /// Optional title update distinguishing omitted, explicit `null` clear, and new string.
    #[serde(default, deserialize_with = "deserialize_title_patch")]
    pub title: TitlePatch,
}

fn deserialize_title_patch<'de, D>(deserializer: D) -> Result<TitlePatch, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(match Option::<String>::deserialize(deserializer)? {
        Some(value) => TitlePatch::Set(value),
        None => TitlePatch::Clear,
    })
}

/// Zero-based cursor coordinates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistentPtyCursor {
    /// Column index.
    pub x: u32,
    /// Row index.
    pub y: u32,
}

/// Response data for `GET /api/experimental/persistent-pty/{ptyID}/snapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistentPtySnapshot {
    /// Terminal metadata.
    pub info: PersistentPtyInfo,
    /// Plain text representation of retained output.
    pub text: String,
    /// Base64-encoded terminal restore bytes (`Uint8Array` wire format).
    pub checkpoint: String,
    /// Current cursor position.
    pub cursor: PersistentPtyCursor,
}

/// Screen buffer section of `PersistentPtyReadResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistentPtyScreen {
    /// Plain screen text.
    pub text: String,
    /// Column count.
    pub cols: u16,
    /// Row count.
    pub rows: u16,
    /// Cursor coordinates.
    pub cursor: PersistentPtyCursor,
}

/// Response data for `GET /api/experimental/session/{sessionID}/terminal/read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistentPtyReadResult {
    /// Terminal ID.
    #[serde(rename = "ptyID")]
    pub pty_id: String,
    /// Active display title.
    pub title: String,
    /// Working directory.
    pub cwd: String,
    /// Active foreground process name, if any.
    #[serde(rename = "foregroundProcess")]
    pub foreground_process: Option<String>,
    /// Visible screen text and dimensions.
    pub screen: PersistentPtyScreen,
}

/// Wrapper `{ "data": T }` used by persistent PTY HTTP endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataResponse<T> {
    /// Endpoint payload.
    pub data: T,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persistent_pty_serializes_explicit_nulls() {
        let info = PersistentPtyInfo {
            id: "pty_01".into(),
            title: "Terminal 1".into(),
            command: "/bin/zsh".into(),
            args: vec!["-l".into()],
            cwd: "/tmp".into(),
            status: PtyStatus::Running,
            pid: 42,
            exit_code: None,
            session_id: "ses_1".into(),
            user_title: None,
            foreground_process: None,
            size: PtySize { cols: 80, rows: 24 },
            output: PersistentPtyOutputRange { head: 0, tail: 0 },
        };
        let val = serde_json::to_value(&info).ok();
        assert_eq!(
            val,
            Some(serde_json::json!({
                "id": "pty_01",
                "title": "Terminal 1",
                "command": "/bin/zsh",
                "args": ["-l"],
                "cwd": "/tmp",
                "status": "running",
                "pid": 42,
                "sessionID": "ses_1",
                "userTitle": null,
                "foregroundProcess": null,
                "size": { "cols": 80, "rows": 24 },
                "output": { "head": 0, "tail": 0 }
            }))
        );
    }

    #[test]
    fn title_patch_distinguishes_absent_from_null() {
        let absent: PersistentPtyUpdateInput =
            serde_json::from_str(r#"{"size":{"cols":100,"rows":30}}"#).unwrap_or_default();
        assert_eq!(absent.title, TitlePatch::Unchanged);

        let cleared: PersistentPtyUpdateInput =
            serde_json::from_str(r#"{"title":null}"#).unwrap_or_default();
        assert_eq!(cleared.title, TitlePatch::Clear);

        let renamed: PersistentPtyUpdateInput =
            serde_json::from_str(r#"{"title":"Build"}"#).unwrap_or_default();
        assert_eq!(renamed.title, TitlePatch::Set("Build".into()));
    }
}
