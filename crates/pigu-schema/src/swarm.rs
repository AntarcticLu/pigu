//! Multi-Agent Team/Swarm and `SubAgent` wire-compatible schemas, helpers, and RPC DTOs.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::permission::PermissionRule;

/// Session metadata key identifying a Swarm's root session.
pub const SWARM_ROOT_SESSION_METADATA_KEY: &str = "piguSwarmRootSessionID";
/// Session metadata key identifying a Swarm member name.
pub const SWARM_MEMBER_METADATA_KEY: &str = "piguSwarmMember";
/// Session metadata key identifying a Swarm member role (`leader` or `worker`).
pub const SWARM_ROLE_METADATA_KEY: &str = "piguSwarmRole";
/// Session metadata key identifying the triggering board message ID.
pub const SWARM_BOARD_MSG_METADATA_KEY: &str = "piguSwarmBoardMessageID";
/// Session metadata key storing collaboration mode (`single` | `subagent` | `swarm`).
pub const COLLABORATION_MODE_METADATA_KEY: &str = "piguCollaborationMode";
/// Canonical roster name for the Team leader.
pub const LEADER_NAME: &str = "leader";

/// Session collaboration mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CollaborationMode {
    /// Standard single-agent chat.
    Single,
    /// Hierarchical Leader -> `SubAgent` delegation.
    Subagent,
    /// Multi-agent peer Team / Swarm with shared group chat and task board.
    Swarm,
}

/// Role inside a Swarm team.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SwarmMemberRole {
    /// Team leader / coordinator.
    #[serde(alias = "coordinator")]
    Leader,
    /// Parallel worker agent.
    Worker,
}

/// Live execution state of a Swarm member.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SwarmMemberStatus {
    /// Currently running an LLM or tool step.
    Working,
    /// Sleeping on the board waiting for `@mention` or task assignment.
    Waiting,
    /// Idle after completing its work.
    Idle,
    /// Last turn failed with an error.
    Error,
    /// Permanently terminated.
    Killed,
}

/// Workspace isolation mode for a local Swarm worker.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SwarmWorkspaceMode {
    /// Share the main workspace directory directly.
    #[default]
    Inherit,
    /// Isolate edits inside a dedicated Git worktree branch.
    Worktree,
}

/// Lifecycle state of a shared Swarm task item.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmTaskStatus {
    /// Not yet started.
    #[default]
    Pending,
    /// Currently claimed and worked on.
    InProgress,
    /// Completed.
    Completed,
    /// Blocked on dependency or input.
    Blocked,
}

/// Status of one tracked tool invocation on a Swarm member.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SwarmToolStatus {
    /// Tool is executing.
    Running,
    /// Tool succeeded.
    Completed,
    /// Tool failed.
    Error,
}

/// Category of a Swarm group-chat message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SwarmMessageKind {
    /// Normal member or user chat post.
    Chat,
    /// Initial worker assignment brief.
    Brief,
    /// System lifecycle notice.
    System,
}

/// Compact activity entry for one tool invocation performed by a Swarm member.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmToolActivity {
    /// Tool call ID.
    pub id: String,
    /// Tool name.
    pub name: String,
    /// Current status.
    pub status: SwarmToolStatus,
    /// Optional short summary.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Last updated timestamp (Unix ms).
    #[serde(rename = "updatedAt")]
    pub updated_at: i64,
}

/// Git worktree inspection summary attached to an isolated worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmWorktreeStats {
    /// Absolute worktree directory path.
    pub directory: String,
    /// Temporary Git branch name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Number of changed/untracked files relative to base commit.
    #[serde(rename = "changedFiles")]
    pub changed_files: usize,
    /// Sorted list of relative changed file paths.
    pub files: Vec<String>,
    /// Whether this worktree's changes have already been merged back into the main workspace.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged: Option<bool>,
}

/// Remote SSH device target for cross-device `SubAgent` or Swarm Worker execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteExecutionTarget {
    /// Unique remote server key (matches synced desktop SSH server key).
    #[serde(rename = "serverKey")]
    pub server_key: String,
    /// Human-readable server display name.
    #[serde(rename = "serverName", skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    /// Target working directory on the remote host (supports `~` expansion).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
}

/// One member (leader or worker) inside a Swarm snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmMember {
    /// Roster name (`leader` or normalized worker name).
    pub name: String,
    /// Role (`leader` or `worker`).
    pub role: SwarmMemberRole,
    /// Backing Pigu session ID (local or remote).
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// Optional model string (`provider/model` or `provider/model#variant`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional assignment brief.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brief: Option<String>,
    /// Workspace mode (`inherit` or `worktree`).
    pub workspace: SwarmWorkspaceMode,
    /// Optional isolated worktree statistics.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<SwarmWorktreeStats>,
    /// Optional cross-SSH remote execution target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<RemoteExecutionTarget>,
    /// Current runtime status.
    pub status: SwarmMemberStatus,
    /// Recent tool activities.
    pub tools: Vec<SwarmToolActivity>,
    /// Optional last error text.
    #[serde(rename = "lastError", skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Creation timestamp (Unix ms).
    #[serde(rename = "createdAt")]
    pub created_at: i64,
    /// Last update timestamp (Unix ms).
    #[serde(rename = "updatedAt")]
    pub updated_at: i64,
}

/// One message posted on a Swarm's shared message board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmBoardMessage {
    /// Unique message ID.
    pub id: String,
    /// Owning Swarm root session ID.
    #[serde(rename = "swarmID")]
    pub swarm_id: String,
    /// Sender name (`user`, `leader`, `<worker>`, or `system`).
    pub from: String,
    /// Extracted `@mention` recipient names (`all`, `leader`, worker names).
    pub mentions: Vec<String>,
    /// Message markdown text.
    pub text: String,
    /// Message category (`chat`, `brief`, `system`).
    pub kind: SwarmMessageKind,
    /// Creation timestamp (Unix ms).
    #[serde(rename = "createdAt")]
    pub created_at: i64,
}

/// One item on the shared Swarm task board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmTaskItem {
    /// Unique task ID (`task_...`).
    pub id: String,
    /// Short task title.
    pub title: String,
    /// Optional detailed description / acceptance criteria.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Current status.
    pub status: SwarmTaskStatus,
    /// Optional owning member name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// Optional prerequisite task IDs.
    #[serde(rename = "dependsOn", skip_serializing_if = "Option::is_none")]
    pub depends_on: Option<Vec<String>>,
    /// Last updated timestamp (Unix ms).
    #[serde(rename = "updatedAt")]
    pub updated_at: i64,
}

/// Full Swarm UI snapshot returned by `opencode.swarm` / `pigu.swarm` RPC methods.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmSnapshot {
    /// Swarm ID (root session ID or draft ID).
    #[serde(rename = "swarmID")]
    pub swarm_id: String,
    /// Workspace directory path.
    pub directory: String,
    /// Optional display title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Whether `directory` is a valid Git repo with a `HEAD` commit (supports worktrees).
    #[serde(rename = "gitAvailable")]
    pub git_available: bool,
    /// Roster of leader + workers.
    pub members: Vec<SwarmMember>,
    /// Shared group-chat board messages.
    pub messages: Vec<SwarmBoardMessage>,
    /// Shared task board items.
    pub tasks: Vec<SwarmTaskItem>,
    /// Count of currently active (`working`) members.
    #[serde(rename = "activeCount")]
    pub active_count: usize,
}

/// RPC input for `swarm.snapshot`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SwarmSnapshotInput {
    /// Optional workspace directory.
    #[serde(default)]
    pub directory: Option<String>,
    /// Optional root or member session ID.
    #[serde(rename = "sessionID", default)]
    pub session_id: Option<String>,
}

/// RPC input for `swarm.post`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmPostInput {
    /// Optional workspace directory.
    #[serde(default)]
    pub directory: Option<String>,
    /// Root or member session ID.
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// Optional explicit sender override (defaults to `"user"`).
    #[serde(default)]
    pub from: Option<String>,
    /// Message text containing optional `@mentions`.
    pub text: String,
}

/// RPC input for `swarm.addMember`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmAddMemberInput {
    /// Optional workspace directory.
    #[serde(default)]
    pub directory: Option<String>,
    /// Optional Swarm root session ID (omitted for pre-session draft roster).
    #[serde(rename = "sessionID", default)]
    pub session_id: Option<String>,
    /// Worker roster name.
    pub name: String,
    /// Optional initial brief.
    #[serde(default)]
    pub brief: Option<String>,
    /// Optional model override (`provider/model`).
    #[serde(default)]
    pub model: Option<String>,
    /// Optional local workspace mode (`inherit` or `worktree`).
    #[serde(default)]
    pub workspace: Option<SwarmWorkspaceMode>,
    /// Optional remote SSH server key or name.
    #[serde(rename = "serverKey", default)]
    pub server_key: Option<String>,
    /// Optional remote SSH server display name.
    #[serde(rename = "serverName", default)]
    pub server_name: Option<String>,
    /// Optional remote directory.
    #[serde(rename = "targetDirectory", default)]
    pub target_directory: Option<String>,
}

/// RPC input for `swarm.removeMember`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmRemoveMemberInput {
    /// Optional workspace directory.
    #[serde(default)]
    pub directory: Option<String>,
    /// Optional Swarm root session ID.
    #[serde(rename = "sessionID", default)]
    pub session_id: Option<String>,
    /// Worker name to kill/remove.
    pub name: String,
}

/// RPC input for `swarm.setMemberModel`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmSetMemberModelInput {
    /// Optional workspace directory.
    #[serde(default)]
    pub directory: Option<String>,
    /// Optional Swarm root session ID.
    #[serde(rename = "sessionID", default)]
    pub session_id: Option<String>,
    /// Member name (`leader` or worker name).
    pub name: String,
    /// Model string (`provider/model` or empty to clear).
    pub model: String,
}

/// RPC input for `swarm.setMemberWorkspace`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmSetMemberWorkspaceInput {
    /// Optional workspace directory.
    #[serde(default)]
    pub directory: Option<String>,
    /// Optional Swarm root session ID.
    #[serde(rename = "sessionID", default)]
    pub session_id: Option<String>,
    /// Worker name.
    pub name: String,
    /// Target workspace mode.
    pub workspace: SwarmWorkspaceMode,
}

/// RPC input for `swarm.setMemberTarget`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmSetMemberTargetInput {
    /// Optional workspace directory.
    #[serde(default)]
    pub directory: Option<String>,
    /// Optional Swarm root session ID.
    #[serde(rename = "sessionID", default)]
    pub session_id: Option<String>,
    /// Worker name.
    pub name: String,
    /// Optional remote SSH server key (omit/empty to return to local).
    #[serde(rename = "serverKey", default)]
    pub server_key: Option<String>,
    /// Optional remote SSH server name.
    #[serde(rename = "serverName", default)]
    pub server_name: Option<String>,
    /// Optional remote directory.
    #[serde(rename = "targetDirectory", default)]
    pub target_directory: Option<String>,
}

/// RPC input for `swarm.stopAll`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmStopAllInput {
    /// Optional workspace directory.
    #[serde(default)]
    pub directory: Option<String>,
    /// Swarm root session ID.
    #[serde(rename = "sessionID")]
    pub session_id: String,
}

/// RPC input for `swarm.mergeWorktree` and `swarm.worktreeDiff`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmWorktreeActionInput {
    /// Optional workspace directory.
    #[serde(default)]
    pub directory: Option<String>,
    /// Swarm root session ID.
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// Worker name whose worktree to inspect or merge.
    pub name: String,
}

/// RPC result for `swarm.mergeWorktree`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmMergeWorktreeResult {
    /// True when the patch merged cleanly.
    pub ok: bool,
    /// Human-readable status or conflict summary.
    pub message: String,
    /// Refreshed Swarm snapshot.
    pub snapshot: SwarmSnapshot,
}

/// RPC result for `swarm.worktreeDiff`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmWorktreeDiffResult {
    /// Combined unified diff string (bounded).
    pub diff: String,
    /// Sorted list of changed/untracked relative file paths.
    pub files: Vec<String>,
}

// ---------------------------------------------------------------------------
// `SubAgent` configuration & run tracking DTOs
// ---------------------------------------------------------------------------

/// Configuration scope for `SubAgent` model overrides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubagentScope {
    /// Global user-level default.
    Global,
    /// Project-specific override.
    Project,
}

/// Execution status of one delegated `SubAgent` run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubagentRunStatus {
    /// Currently executing.
    Running,
    /// Completed successfully.
    Completed,
    /// Failed with an error.
    Error,
    /// Idle / waiting.
    Idle,
}

/// Configurable `SubAgent` role entry returned inside [`SubagentSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentRole {
    /// Unique agent ID (`explore`, `general`, or custom agent filename).
    pub id: String,
    /// Display name.
    pub name: String,
    /// Short description.
    pub description: String,
    /// Built-in vs project custom agent.
    pub builtin: bool,
    /// Whether this role is enabled for the active project.
    pub enabled: bool,
    /// Whether this role is read-only.
    #[serde(rename = "readOnly")]
    pub read_only: bool,
    /// Optional role system prompt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    /// Optional max step limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<u32>,
    /// Role permission ruleset.
    pub permissions: Vec<PermissionRule>,
    /// Global configured model string.
    #[serde(rename = "globalModel", skip_serializing_if = "Option::is_none")]
    pub global_model: Option<String>,
    /// Project-specific model override string.
    #[serde(rename = "projectModel", skip_serializing_if = "Option::is_none")]
    pub project_model: Option<String>,
    /// Resolved effective model string.
    #[serde(rename = "effectiveModel", skip_serializing_if = "Option::is_none")]
    pub effective_model: Option<String>,
    /// Role's own declared default model.
    #[serde(rename = "configuredModel", skip_serializing_if = "Option::is_none")]
    pub configured_model: Option<String>,
    /// Optional cross-SSH remote execution target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<RemoteExecutionTarget>,
}

/// Active or completed `SubAgent` child run record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentRun {
    /// Child session ID (local or remote).
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// Parent session ID that spawned this subagent.
    #[serde(rename = "parentSessionID")]
    pub parent_session_id: String,
    /// Short task label.
    pub title: String,
    /// `SubAgent` role ID.
    pub agent: String,
    /// Resolved model string.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional remote SSH server key.
    #[serde(rename = "serverKey", skip_serializing_if = "Option::is_none")]
    pub server_key: Option<String>,
    /// Optional remote SSH server display name.
    #[serde(rename = "serverName", skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    /// Working directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
    /// Current run status.
    pub status: SubagentRunStatus,
    /// Creation timestamp (Unix ms).
    #[serde(rename = "createdAt")]
    pub created_at: i64,
    /// Last update timestamp (Unix ms).
    #[serde(rename = "updatedAt")]
    pub updated_at: i64,
}

/// Full `SubAgent` panel snapshot returned by `opencode.subagent` / `pigu.subagent` RPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentSnapshot {
    /// Project workspace directory.
    pub directory: String,
    /// Available `SubAgent` roles.
    pub roles: Vec<SubagentRole>,
    /// Recent and running child `SubAgent` runs.
    pub runs: Vec<SubagentRun>,
}

/// RPC input for `subagent.snapshot`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SubagentSnapshotInput {
    /// Optional project directory.
    #[serde(default)]
    pub directory: Option<String>,
    /// Optional parent session ID.
    #[serde(rename = "sessionID", default)]
    pub session_id: Option<String>,
}

/// RPC input for `subagent.setModel`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentSetModelInput {
    /// `global` or `project`.
    pub scope: SubagentScope,
    /// Project directory when `scope == Project`.
    #[serde(default)]
    pub directory: Option<String>,
    /// Target `SubAgent` role ID.
    #[serde(rename = "agentID")]
    pub agent_id: String,
    /// Model string (`provider/model` or empty to reset).
    pub model: String,
}

/// RPC input for `subagent.setEnabled`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentSetEnabledInput {
    /// Project directory.
    #[serde(default)]
    pub directory: Option<String>,
    /// Target `SubAgent` role ID.
    #[serde(rename = "agentID")]
    pub agent_id: String,
    /// Enabled state.
    pub enabled: bool,
}

/// RPC input for `subagent.setTarget`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentSetTargetInput {
    /// Project directory.
    #[serde(default)]
    pub directory: Option<String>,
    /// Target `SubAgent` role ID.
    #[serde(rename = "agentID")]
    pub agent_id: String,
    /// Remote SSH server key (omit/empty to run locally).
    #[serde(rename = "serverKey", default)]
    pub server_key: Option<String>,
    /// Remote SSH server name.
    #[serde(rename = "serverName", default)]
    pub server_name: Option<String>,
    /// Target directory on remote SSH host.
    #[serde(rename = "targetDirectory", default)]
    pub target_directory: Option<String>,
}

// ---------------------------------------------------------------------------
// Name validation & @mention extraction helpers
// ---------------------------------------------------------------------------

/// Normalizes a candidate worker roster name to trimmed lowercase.
#[must_use]
pub fn normalize_worker_name(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

/// Validates a worker roster name (1..=24 chars `[a-z0-9][a-z0-9_-]*`, excluding reserved names).
#[must_use]
pub fn is_valid_worker_name(raw: &str) -> bool {
    let name = normalize_worker_name(raw);
    if name.is_empty() || name.len() > 24 {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return false;
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_') {
        return false;
    }
    if matches!(
        name.as_str(),
        "all" | "leader" | "coordinator" | "user" | "system"
    ) {
        return false;
    }
    if name.starts_with("leader-") || name.starts_with("coordinator-") {
        return false;
    }
    true
}

/// Extracts explicit `@mentions` matching known team members, `leader`, or `all`, ignoring
/// email addresses and scoped package names such as `@pigu/core`.
#[must_use]
pub fn extract_mentions(text: &str, known_members: &[String]) -> Vec<String> {
    let mut allowed: HashSet<String> = HashSet::with_capacity(known_members.len() + 2);
    allowed.insert("all".to_owned());
    allowed.insert(LEADER_NAME.to_owned());
    for m in known_members {
        allowed.insert(m.to_ascii_lowercase());
    }

    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let bytes = text.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'@' {
            let valid_before = i == 0 || {
                let prev = bytes[i - 1];
                !(prev.is_ascii_alphanumeric() || matches!(prev, b'_' | b'/' | b'@' | b'.'))
            };
            if valid_before {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len() && end - start < 24 {
                    let b = bytes[end];
                    if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
                        end += 1;
                    } else {
                        break;
                    }
                }
                let valid_after = end == bytes.len() || {
                    let next = bytes[end];
                    !(next.is_ascii_alphanumeric()
                        || matches!(next, b'_' | b'/' | b'.' | b':' | b'-'))
                };
                if end > start && valid_after {
                    let token = text[start..end].to_ascii_lowercase();
                    if allowed.contains(&token) && seen.insert(token.clone()) {
                        found.push(token);
                    }
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_worker_names_and_extracts_mentions_cleanly() {
        assert!(is_valid_worker_name("frontend-1"));
        assert!(is_valid_worker_name("db_auditor"));
        assert!(!is_valid_worker_name("leader"));
        assert!(!is_valid_worker_name("all"));
        assert!(!is_valid_worker_name("leader-2"));
        assert!(!is_valid_worker_name("has space"));

        let known = vec!["frontend".to_owned(), "backend".to_owned()];
        let mentions = extract_mentions(
            "Hey @frontend and @leader, check user@frontend.com and @backend/pkg, cc @all!",
            &known,
        );
        assert_eq!(mentions, vec!["frontend", "leader", "all"]);
    }
}
