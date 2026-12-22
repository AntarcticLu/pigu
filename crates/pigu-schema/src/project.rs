//! Project inventory and update schemas.

use serde::{Deserialize, Serialize};

/// Optional icon styling metadata for a project.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectIcon {
    /// Auto-discovered icon URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// User-overridden icon URL or identifier.
    #[serde(rename = "override", skip_serializing_if = "Option::is_none")]
    pub icon_override: Option<String>,
    /// Accent color token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

/// Project workspace lifecycle commands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectCommands {
    /// Startup script executed when creating a new worktree.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
}

/// Project activity timestamps (Unix milliseconds).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectTime {
    /// Creation timestamp (ms).
    pub created: i64,
    /// Last update timestamp (ms).
    pub updated: i64,
    /// Last activity timestamp (ms).
    pub active: i64,
    /// Archive timestamp (ms), omitted when active.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived: Option<i64>,
}

/// Project record returned by `GET /api/project` and `PATCH /api/project/{projectID}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInfo {
    /// Stable project ID (`global` or VCS root hash).
    pub id: String,
    /// Canonical project directory path.
    pub canonical: String,
    /// Optional VCS provider name (e.g. `"git"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vcs: Option<String>,
    /// Optional custom display name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional icon metadata.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<ProjectIcon>,
    /// Optional lifecycle commands.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commands: Option<ProjectCommands>,
    /// Project timestamps.
    pub time: ProjectTime,
    /// Associated sandbox/worktree directories.
    pub sandboxes: Vec<String>,
}

/// Request payload for `PATCH /api/project/{projectID}`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectUpdateInput {
    /// Optional updated canonical directory path.
    #[serde(default)]
    pub canonical: Option<String>,
    /// Optional updated display name.
    #[serde(default)]
    pub name: Option<String>,
    /// Optional updated icon metadata.
    #[serde(default)]
    pub icon: Option<ProjectIcon>,
    /// Optional updated workspace commands.
    #[serde(default)]
    pub commands: Option<ProjectCommands>,
}
