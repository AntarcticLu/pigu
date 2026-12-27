//! Atomic JSON file persistence for Swarm state, pre-session Draft rosters, and `SubAgent` config.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use pigu_schema::provider::ModelRef;
use pigu_schema::swarm::{
    LEADER_NAME, RemoteExecutionTarget, SwarmBoardMessage, SwarmMember, SwarmMemberRole,
    SwarmMemberStatus, SwarmSnapshot, SwarmTaskItem, SwarmToolActivity, SwarmWorkspaceMode,
    SwarmWorktreeStats,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::SwarmResult;

const SWARMS_DIRNAME: &str = "pigu-swarms";
const DRAFTS_FILENAME: &str = "drafts.json";
const SUBAGENT_MODELS_FILENAME: &str = "pigu-subagent-models.json";

/// Maximum automatic `@mention` wake hops allowed per Swarm before requiring user intervention.
pub const MAX_AUTO_WAKE_CHAIN: u32 = 24;
/// Maximum board messages persisted per Swarm.
pub const MAX_BOARD_MESSAGES: usize = 300;
/// Maximum recent tool activities retained per member.
pub const MAX_TOOL_HISTORY: usize = 30;

/// Stored member record inside `pigu-swarms/<swarmID>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredMember {
    /// Roster name (`leader` or worker name).
    pub name: String,
    /// Role (`leader` or `worker`; transparently migrates legacy `coordinator`).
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
    /// Workspace isolation mode.
    #[serde(default)]
    pub workspace: SwarmWorkspaceMode,
    /// Optional isolated worktree summary.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<SwarmWorktreeStats>,
    /// Base commit SHA when worktree was created.
    #[serde(rename = "worktreeBaseCommit", skip_serializing_if = "Option::is_none")]
    pub worktree_base_commit: Option<String>,
    /// Optional remote SSH execution target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<RemoteExecutionTarget>,
    /// Whether the remote worker session has received its initial system brief.
    #[serde(rename = "remoteInitialized", skip_serializing_if = "Option::is_none")]
    pub remote_initialized: Option<bool>,
    /// Live runtime status.
    pub status: SwarmMemberStatus,
    /// Recent tool activities.
    #[serde(default)]
    pub tools: Vec<SwarmToolActivity>,
    /// Last error text, if any.
    #[serde(rename = "lastError", skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Board message index last delivered to this member.
    #[serde(rename = "lastSeenMessageIndex", default)]
    pub last_seen_message_index: usize,
    /// Creation timestamp (Unix ms).
    #[serde(rename = "createdAt")]
    pub created_at: i64,
    /// Last update timestamp (Unix ms).
    #[serde(rename = "updatedAt")]
    pub updated_at: i64,
}

/// Full persisted Swarm file stored at `<data_dir>/pigu-swarms/<swarmID>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredSwarm {
    /// Schema version (`1`).
    pub version: u32,
    /// Swarm ID (root session ID).
    #[serde(rename = "swarmID")]
    pub swarm_id: String,
    /// Workspace directory.
    pub directory: String,
    /// Optional display title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Whether `directory` supports Git worktrees.
    #[serde(rename = "gitAvailable", default)]
    pub git_available: bool,
    /// Leader + workers roster.
    #[serde(default)]
    pub members: Vec<StoredMember>,
    /// Shared group-chat board messages.
    #[serde(default)]
    pub messages: Vec<SwarmBoardMessage>,
    /// Shared task board items.
    #[serde(default)]
    pub tasks: Vec<SwarmTaskItem>,
    /// Auto-wake chain counter preventing infinite bot loops.
    #[serde(rename = "autoWakeChainCount", default)]
    pub auto_wake_chain_count: u32,
    /// Creation timestamp (Unix ms).
    #[serde(rename = "createdAt")]
    pub created_at: i64,
    /// Last update timestamp (Unix ms).
    #[serde(rename = "updatedAt")]
    pub updated_at: i64,
}

impl StoredSwarm {
    /// Converts this stored Swarm into its public wire [`SwarmSnapshot`].
    #[must_use]
    pub fn to_snapshot(&self) -> SwarmSnapshot {
        let active_count = self
            .members
            .iter()
            .filter(|m| m.status == SwarmMemberStatus::Working)
            .count();
        let members = self
            .members
            .iter()
            .map(|m| SwarmMember {
                name: m.name.clone(),
                role: m.role,
                session_id: m.session_id.clone(),
                model: m.model.clone(),
                brief: m.brief.clone(),
                workspace: m.workspace,
                worktree: m.worktree.clone(),
                target: m.target.clone(),
                status: m.status,
                tools: m.tools.clone(),
                last_error: m.last_error.clone(),
                created_at: m.created_at,
                updated_at: m.updated_at,
            })
            .collect();
        SwarmSnapshot {
            swarm_id: self.swarm_id.clone(),
            directory: self.directory.clone(),
            title: self.title.clone(),
            git_available: self.git_available,
            members,
            messages: self.messages.clone(),
            tasks: self.tasks.clone(),
            active_count,
        }
    }

    /// Normalizes any legacy `coordinator` naming into `leader`.
    pub fn normalize_legacy(&mut self) {
        for member in &mut self.members {
            if member.role == SwarmMemberRole::Leader {
                LEADER_NAME.clone_into(&mut member.name);
            }
        }
        for msg in &mut self.messages {
            if msg.from == "coordinator" {
                LEADER_NAME.clone_into(&mut msg.from);
            }
            for mention in &mut msg.mentions {
                if mention == "coordinator" {
                    LEADER_NAME.clone_into(mention);
                }
            }
        }
        for task in &mut self.tasks {
            if task.owner.as_deref() == Some("coordinator") {
                task.owner = Some(LEADER_NAME.to_owned());
            }
        }
    }
}

/// Pre-session draft worker configuration before a Swarm session starts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DraftWorker {
    /// Worker roster name.
    pub name: String,
    /// Optional model string.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional assignment brief.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brief: Option<String>,
    /// Workspace mode.
    #[serde(default)]
    pub workspace: SwarmWorkspaceMode,
    /// Optional cross-SSH remote execution target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<RemoteExecutionTarget>,
    /// Creation timestamp (Unix ms).
    #[serde(rename = "createdAt")]
    pub created_at: i64,
}

/// Pre-session draft Team configuration per project directory.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DraftProject {
    /// Optional leader model override.
    #[serde(
        rename = "leaderModel",
        alias = "coordinatorModel",
        skip_serializing_if = "Option::is_none"
    )]
    pub leader_model: Option<String>,
    /// Draft workers list.
    #[serde(default)]
    pub workers: Vec<DraftWorker>,
}

/// Persistent map of per-project pre-session Swarm drafts (`drafts.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DraftStore {
    /// Schema version (`1`).
    pub version: u32,
    /// Drafts keyed by normalized directory path.
    #[serde(default)]
    pub projects: BTreeMap<String, DraftProject>,
}

impl Default for DraftStore {
    fn default() -> Self {
        Self {
            version: 1,
            projects: BTreeMap::new(),
        }
    }
}

/// Persistent `SubAgent` model, enablement, and remote-target store (`pigu-subagent-models.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentModelStore {
    /// Schema version (`1`).
    pub version: u32,
    /// Global agent -> model string map.
    #[serde(default)]
    pub global: BTreeMap<String, String>,
    /// Per-project directory -> (agent -> model string) map.
    #[serde(default)]
    pub projects: BTreeMap<String, BTreeMap<String, String>>,
    /// Per-project explicitly enabled built-in `SubAgent` IDs.
    #[serde(rename = "projectEnabledBuiltins", default)]
    pub project_enabled_builtins: BTreeMap<String, Vec<String>>,
    /// Per-project explicitly disabled custom `SubAgent` IDs.
    #[serde(rename = "projectDisabledCustom", default)]
    pub project_disabled_custom: BTreeMap<String, Vec<String>>,
    /// Per-project remote SSH execution targets keyed by `agentID`.
    #[serde(rename = "projectTargets", default)]
    pub project_targets: BTreeMap<String, BTreeMap<String, RemoteExecutionTarget>>,
}

impl Default for SubagentModelStore {
    fn default() -> Self {
        Self {
            version: 1,
            global: BTreeMap::new(),
            projects: BTreeMap::new(),
            project_enabled_builtins: BTreeMap::new(),
            project_disabled_custom: BTreeMap::new(),
            project_targets: BTreeMap::new(),
        }
    }
}

/// Normalizes a directory path string for consistent map lookup.
#[must_use]
pub fn normalize_directory(directory: Option<&str>) -> String {
    let trimmed = directory.unwrap_or("").trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let stripped = trimmed.trim_end_matches(['/', '\\']);
    if stripped.is_empty() {
        trimmed.to_owned()
    } else {
        stripped.to_owned()
    }
}

/// Parses `"providerID/modelID"` or `"providerID/modelID#variant"` into a [`ModelRef`].
#[must_use]
pub fn parse_model_ref_str(raw: Option<&str>) -> Option<ModelRef> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (provider_id, rest) = trimmed.split_once('/')?;
    let provider_id = provider_id.trim();
    let rest = rest.trim();
    if provider_id.is_empty() || rest.is_empty() {
        return None;
    }
    let (model_id, variant) = match rest.split_once('#') {
        Some((m, v)) => (
            m.trim(),
            (!v.trim().is_empty()).then(|| v.trim().to_owned()),
        ),
        None => (rest, None),
    };
    if model_id.is_empty() {
        return None;
    }
    Some(ModelRef {
        id: model_id.to_owned(),
        provider_id: provider_id.to_owned(),
        variant,
    })
}

/// Formats a [`ModelRef`] into `"providerID/modelID"` or `"providerID/modelID#variant"`.
#[must_use]
pub fn format_model_ref(model: &ModelRef) -> String {
    match &model.variant {
        Some(v) if !v.trim().is_empty() => format!("{}/{}#{v}", model.provider_id, model.id),
        _ => format!("{}/{}", model.provider_id, model.id),
    }
}

fn safe_file_name(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn swarm_file_path(data_dir: &Path, swarm_id: &str) -> PathBuf {
    data_dir
        .join(SWARMS_DIRNAME)
        .join(format!("{}.json", safe_file_name(swarm_id)))
}

fn draft_file_path(data_dir: &Path) -> PathBuf {
    data_dir.join(SWARMS_DIRNAME).join(DRAFTS_FILENAME)
}

fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> SwarmResult<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("json.{}.tmp", Uuid::new_v4().simple()));
    let content = format!("{}\n", serde_json::to_string_pretty(value)?);
    std::fs::write(&tmp, content.as_bytes())?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Reads one persisted Swarm state file from `<data_dir>/pigu-swarms/<swarm_id>.json`.
#[must_use]
pub fn read_swarm(data_dir: &Path, swarm_id: &str) -> Option<StoredSwarm> {
    if swarm_id.trim().is_empty() {
        return None;
    }
    let path = swarm_file_path(data_dir, swarm_id);
    let raw = std::fs::read_to_string(&path).ok()?;
    let mut parsed: StoredSwarm = serde_json::from_str(&raw).ok()?;
    parsed.normalize_legacy();
    Some(parsed)
}

/// Atomically writes a Swarm state file.
pub fn write_swarm(data_dir: &Path, swarm: &StoredSwarm) -> SwarmResult<()> {
    atomic_write_json(&swarm_file_path(data_dir, &swarm.swarm_id), swarm)
}

/// Removes a persisted Swarm state file from `<data_dir>/pigu-swarms/<swarm_id>.json`.
pub fn delete_swarm(data_dir: &Path, swarm_id: &str) {
    if swarm_id.trim().is_empty() {
        return;
    }
    let _ = std::fs::remove_file(swarm_file_path(data_dir, swarm_id));
}

/// Reads `drafts.json` from `<data_dir>/pigu-swarms/drafts.json`.
#[must_use]
pub fn read_draft_store(data_dir: &Path) -> DraftStore {
    let path = draft_file_path(data_dir);
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<DraftStore>(&raw).ok())
        .unwrap_or_default()
}

/// Atomically persists `drafts.json`.
pub fn write_draft_store(data_dir: &Path, store: &DraftStore) -> SwarmResult<()> {
    atomic_write_json(&draft_file_path(data_dir), store)
}

/// Reads `pigu-subagent-models.json` from `config_dir` (with read-only fallback to legacy `~/.config/opencode`).
#[must_use]
pub fn read_subagent_store(config_dir: &Path, home_dir: &Path) -> SubagentModelStore {
    let primary = config_dir.join(SUBAGENT_MODELS_FILENAME);
    if let Ok(raw) = std::fs::read_to_string(&primary)
        && let Ok(parsed) = serde_json::from_str::<SubagentModelStore>(&raw)
    {
        return parsed;
    }
    let legacy = home_dir
        .join(".config")
        .join("opencode")
        .join(SUBAGENT_MODELS_FILENAME);
    std::fs::read_to_string(&legacy)
        .ok()
        .and_then(|raw| serde_json::from_str::<SubagentModelStore>(&raw).ok())
        .unwrap_or_default()
}

/// Atomically writes `pigu-subagent-models.json` to `config_dir`.
pub fn write_subagent_store(config_dir: &Path, store: &SubagentModelStore) -> SwarmResult<()> {
    atomic_write_json(&config_dir.join(SUBAGENT_MODELS_FILENAME), store)
}

/// Returns current Unix epoch milliseconds.
#[must_use]
pub fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}
