//! Project worktree inventory and operation schemas.

use serde::{Deserialize, Serialize};

/// Saved worktree entry returned by `GET /api/worktree`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeDirectory {
    /// Canonical absolute path of the worktree.
    pub directory: String,
    /// Strategy identifier that owns this worktree (e.g. `"git"`), if managed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strategy: Option<String>,
}

/// Response payload for `POST /api/worktree`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeInfo {
    /// Canonical absolute path of the newly created worktree.
    pub directory: String,
}

/// Request payload for `POST /api/worktree`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeCreateInput {
    /// Target project ID.
    #[serde(rename = "projectID")]
    pub project_id: String,
    /// Optional source checkout directory to branch from.
    #[serde(default)]
    pub from: Option<String>,
    /// Optional ref/branch name to check out.
    #[serde(default)]
    pub branch: Option<String>,
    /// Optional parent directory for the new worktree.
    #[serde(default)]
    pub directory: Option<String>,
    /// Optional folder name for the new worktree.
    #[serde(default)]
    pub name: Option<String>,
}

/// Request payload for `DELETE /api/worktree`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeRemoveInput {
    /// Target project ID.
    #[serde(rename = "projectID")]
    pub project_id: String,
    /// Worktree directory to remove.
    pub directory: String,
    /// Whether to force removal despite uncommitted changes.
    pub force: bool,
}

/// Request payload for `POST /api/worktree/refresh`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeRefreshInput {
    /// Target project ID.
    #[serde(rename = "projectID")]
    pub project_id: String,
}
