//! Version control (Git) status, branch, base, and diff schemas.

use serde::{Deserialize, Serialize};

/// Current and default branch summary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VcsBranch {
    /// Active checked-out branch name, if not detached.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    /// Repository default branch name (e.g. `main` or `dev`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

/// Response payload for `GET /api/vcs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VcsInfo {
    /// Detected VCS provider identifier (e.g. `"git"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Branch metadata.
    pub branch: VcsBranch,
}

/// How the review base branch was inferred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VcsBaseSource {
    /// Inferred from Git reflog branch-creation history.
    Reflog,
    /// Matched the repository default branch.
    Default,
}

/// Response payload for `GET /api/vcs/base`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VcsBase {
    /// Short branch name.
    pub name: String,
    /// Full Git ref (e.g. `refs/heads/main` or `refs/remotes/origin/main`).
    #[serde(rename = "ref")]
    pub git_ref: String,
    /// Discovery source.
    pub source: VcsBaseSource,
}

/// Diff comparison mode for `GET /api/vcs/diff`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VcsMode {
    /// Diff `HEAD` against the working copy.
    Working,
    /// Diff merge-base against the working copy.
    Branch,
    /// Diff merge-base against `HEAD`.
    Committed,
}

/// How untracked entries are expanded during diffing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VcsUntracked {
    /// Enumerate every untracked file individually.
    Files,
    /// Collapse untracked folders into `dir/` entries.
    Folders,
}

/// Change classification shared by `VcsFileStatus` and `FileDiffInfo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileChangeStatus {
    /// Newly added or untracked file.
    Added,
    /// Deleted file.
    Deleted,
    /// Modified file.
    Modified,
}

/// One uncommitted file change returned by `GET /api/vcs/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VcsFileStatus {
    /// Repository-relative file path.
    pub file: String,
    /// Count of added lines.
    pub additions: u64,
    /// Count of deleted lines.
    pub deletions: u64,
    /// Change kind.
    pub status: FileChangeStatus,
}

/// One unified diff entry returned by `GET /api/vcs/diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiffInfo {
    /// Repository-relative file path (or `dir/` for folder entries).
    pub file: String,
    /// Unified patch text (may be an empty header patch when capped).
    pub patch: String,
    /// Count of added lines.
    pub additions: u64,
    /// Count of deleted lines.
    pub deletions: u64,
    /// Change kind.
    pub status: FileChangeStatus,
    /// Marks a truncated folder summary entry when true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub more: Option<bool>,
}
