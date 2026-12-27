//! Permission rules, interactive approval requests, and saved project permissions.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Policy decision evaluated for a permission rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PermissionDecision {
    /// Automatically permit matching actions.
    Allow,
    /// Automatically reject matching actions.
    Deny,
    /// Prompt the user interactively before proceeding.
    Ask,
}

/// One pattern rule inside an agent or session permission ruleset.
///
/// Serializes using canonical Protocol wire field names (`resource`, `effect`) while
/// also accepting legacy Rust aliases (`pattern`, `decision`) on deserialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionRule {
    /// Action category (`"shell"`, `"edit"`, `"write"`, `"read"`, `"webfetch"`, `"mcp"`, `"*"`).
    pub action: String,
    /// Glob/pattern resource matcher (e.g. `"*"`, `"git status*"`, `"/etc/*"`).
    #[serde(rename = "resource", alias = "pattern")]
    pub pattern: String,
    /// Rule decision (`allow`, `deny`, `ask`).
    #[serde(rename = "effect", alias = "decision")]
    pub decision: PermissionDecision,
}

/// User reply decision for a pending permission prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PermissionReplyDecision {
    /// Allow this single tool invocation.
    Once,
    /// Allow now and persist a saved project permission rule for matching resources.
    Always,
    /// Deny this tool invocation.
    Reject,
}

/// Pending permission approval request returned by `/api/permission/request` and `/api/session/{id}/permission`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionRequest {
    /// Unique request ID (`perm_...`).
    pub id: String,
    /// Owning session ID.
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// Action category (`"shell"`, `"edit"`, `"write"`, `"mcp"`, etc.).
    pub action: String,
    /// Concrete target resources being authorized.
    pub resources: Vec<String>,
    /// Patterns saved if the user replies `"always"`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub save: Vec<String>,
    /// Optional structured metadata for UI display (tool name, diff preview, cwd, etc.).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    /// Optional origin descriptor (tool call ID, message ID, etc.).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<Value>,
    /// Optional agent ID requesting approval.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Creation timestamp (Unix ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created: Option<i64>,
}

/// Request body for `POST /api/session/{sessionID}/permission`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionCreateInput {
    /// Optional caller-supplied permission request ID.
    #[serde(default)]
    pub id: Option<String>,
    /// Action category.
    pub action: String,
    /// Target resource list.
    pub resources: Vec<String>,
    /// Optional save patterns when approved with `"always"`.
    #[serde(default)]
    pub save: Vec<String>,
    /// Optional metadata.
    #[serde(default)]
    pub metadata: Option<Value>,
    /// Optional source info.
    #[serde(default)]
    pub source: Option<Value>,
    /// Optional agent ID.
    #[serde(default)]
    pub agent: Option<String>,
}

/// Request body for `POST /api/session/{sessionID}/permission/{requestID}/reply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionReplyInput {
    /// Approval decision (`once`, `always`, `reject`).
    pub decision: PermissionReplyDecision,
    /// Optional explanation message passed back to the model when rejecting.
    #[serde(default)]
    pub message: Option<String>,
}

/// Persisted project-level saved permission row stored in `pigu.db` (`permission` table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionSaved {
    /// Unique saved permission ID.
    pub id: String,
    /// Owning project ID.
    #[serde(rename = "projectID")]
    pub project_id: String,
    /// Action category (`"shell"`, `"edit"`, etc.).
    pub action: String,
    /// Allowed resource pattern.
    pub resource: String,
    /// Creation timestamp (Unix ms).
    #[serde(rename = "timeCreated")]
    pub time_created: i64,
    /// Last modification timestamp (Unix ms).
    #[serde(rename = "timeUpdated")]
    pub time_updated: i64,
}

/// Request body for `PATCH /api/permission/saved/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionSavedUpdateInput {
    /// Optional updated action category.
    #[serde(default)]
    pub action: Option<String>,
    /// Optional updated resource pattern.
    #[serde(default)]
    pub resource: Option<String>,
}
