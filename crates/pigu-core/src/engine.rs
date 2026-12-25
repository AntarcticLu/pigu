//! Explicit single-step session execution engine, durable inbox promoter, compaction, and
//! process-local [`SessionEngine`] run coordinator.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use pigu_db::{
    DbError, EnqueueInboxOutcome, PiguDb, SessionListFilter, generate_ascending_message_id,
};
use pigu_providers::{
    AssistantMessageBlock, ChatMessage, ChatRequest, NativeCliContext, NativeMcpBridgeConfig,
    ProviderRegistry, StreamChunk, UserContentPart, parse_image_data_uri, run_native_compact,
    supports_native_slash_command,
};
use pigu_pty::memory::{MemoryStore, MemoryStoreConfig};
use pigu_pty::skill::{SkillDiscoveryConfig, discover_skills};
use pigu_pty::snapshot::SnapshotStore;
use pigu_schema::event::event_types;
use pigu_schema::memory::MemorySnapshotInput;
use pigu_schema::permission::PermissionDecision;
use pigu_schema::provider::ModelRef;
use pigu_schema::session::{
    AssistantContent, AssistantTime, CreatedTime, ExternalSourceApp, InboxDelivery,
    PromptFileAttachment, ReasoningTime, SessionCompactInput, SessionCreateInput, SessionError,
    SessionInboxItem, SessionInfo, SessionMessage, SessionOutcome, SessionPromptInput,
    SessionRevert, SessionRevertStageInput, SessionSyntheticInput, SessionUpdateInput, ShellTime,
    StepSnapshot, TokenUsage, ToolCallState, ToolOutputContent, ToolTime,
};
use pigu_schema::swarm::{
    SWARM_MEMBER_METADATA_KEY, SWARM_ROLE_METADATA_KEY, SWARM_ROOT_SESSION_METADATA_KEY,
};
use pigu_schema::vcs::FileDiffInfo;
use pigu_tools::vscode::{default_bridge_config_path, fetch_vscode_state, format_vscode_context};
use pigu_tools::{McpManager, TodoStore, ToolContext, ToolRegistry};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify, mpsc};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::agent::AgentRegistry;
use crate::bus::EventBus;
use crate::error::{CoreError, CoreResult};
use crate::form::FormBroker;
use crate::mcp_bridge::{BuiltinMcpBridge, McpBridgeLeaseSpec};
use crate::permission::PermissionBroker;

const DEFAULT_MAX_STEPS: u32 = 40;
const MAX_RECOVERY_ATTEMPTS: u32 = 3;
const MAX_TRANSIENT_RETRIES: u32 = 5;
const MAX_TIMEOUT_RETRIES: u32 = 3;
const MAX_MID_STREAM_CONTINUATIONS: u32 = 2;
const SILENT_RETRY_ATTEMPTS: u32 = 2;
const SILENT_RETRY_MAX_DELAY_MS: u64 = 3_000;
const CONTINUE_AFTER_INCOMPLETE_STREAM: &str = "The previous response was interrupted. Continue from where you left off without repeating completed content.";

/// Configuration parameters for instantiating [`SessionEngine`].
#[derive(Debug, Clone)]
pub struct SessionEngineConfig {
    /// Default working directory used when a session creation omits `location`.
    pub default_directory: PathBuf,
    /// User home directory (used for VS Code bridge, skills, memory, native CLIs).
    pub home_dir: PathBuf,
    /// Pigu configuration directory (`~/.config/pigu`).
    pub config_dir: PathBuf,
    /// Visual Markdown memory data directory (`~/.local/share/pigu`).
    pub memory_data_dir: PathBuf,
    /// Automatically allow all permission requests (useful for non-interactive CLI `--yes` or tests).
    pub auto_approve_permissions: bool,
}

struct ActiveDrain {
    cancel: CancellationToken,
    shutdown_flag: Arc<AtomicBool>,
    done: Arc<Notify>,
    pending_rewake: Arc<AtomicBool>,
}

/// Core Pigu session engine coordinating durable SQLite state, SSE events, tools, MCP,
/// permissions, forms, and explicit single-step LLM execution.
#[derive(Clone)]
pub struct SessionEngine {
    inner: Arc<EngineInner>,
}

struct EngineInner {
    config: SessionEngineConfig,
    db: PiguDb,
    bus: EventBus,
    providers: ProviderRegistry,
    agents: AgentRegistry,
    tools: ToolRegistry,
    mcp_bridge: BuiltinMcpBridge,
    permissions: PermissionBroker,
    forms: FormBroker,
    memory: MemoryStore,
    skill_config: SkillDiscoveryConfig,
    snapshots: SnapshotStore,
    todos: TodoStore,
    active: Mutex<BTreeMap<String, ActiveDrain>>,
    shutting_down: AtomicBool,
}

impl SessionEngine {
    /// Constructs a new [`SessionEngine`] wiring DB, SSE bus, providers, tools, MCP, permissions, and forms.
    #[must_use]
    pub fn new(
        config: SessionEngineConfig,
        db: PiguDb,
        providers: ProviderRegistry,
        mcp: McpManager,
    ) -> Self {
        let bus = EventBus::default();
        let agents = AgentRegistry::with_builtins();
        let tools = ToolRegistry::with_defaults(mcp);
        let mcp_bridge = BuiltinMcpBridge::new(tools.clone());
        let permissions = PermissionBroker::new(
            db.clone(),
            bus.clone(),
            agents.clone(),
            config.auto_approve_permissions,
        );
        let forms = FormBroker::new(db.clone(), bus.clone());
        let memory = MemoryStore::new(MemoryStoreConfig {
            data_dir: config.memory_data_dir.clone(),
            home_dir: config.home_dir.clone(),
            config_dir: config.config_dir.clone(),
        });
        let skill_config = SkillDiscoveryConfig {
            home_dir: config.home_dir.clone(),
            config_dir: config.config_dir.clone(),
        };
        let snapshots = SnapshotStore::new(config.memory_data_dir.clone());
        Self {
            inner: Arc::new(EngineInner {
                config,
                db,
                bus,
                providers,
                agents,
                tools,
                mcp_bridge,
                permissions,
                forms,
                memory,
                skill_config,
                snapshots,
                todos: TodoStore::new(),
                active: Mutex::new(BTreeMap::new()),
                shutting_down: AtomicBool::new(false),
            }),
        }
    }

    /// Reference to the underlying SQLite database.
    #[must_use]
    pub fn db(&self) -> &PiguDb {
        &self.inner.db
    }

    /// Reference to the real-time SSE [`EventBus`].
    #[must_use]
    pub fn bus(&self) -> &EventBus {
        &self.inner.bus
    }

    /// Reference to the [`ProviderRegistry`].
    #[must_use]
    pub fn providers(&self) -> &ProviderRegistry {
        &self.inner.providers
    }

    /// Reference to the [`AgentRegistry`].
    #[must_use]
    pub fn agents(&self) -> &AgentRegistry {
        &self.inner.agents
    }

    /// Reference to the [`ToolRegistry`].
    #[must_use]
    pub fn tools(&self) -> &ToolRegistry {
        &self.inner.tools
    }

    /// Reference to the managed [`McpManager`].
    #[must_use]
    pub fn mcp(&self) -> &McpManager {
        self.inner.tools.mcp()
    }

    /// Reference to the interactive [`PermissionBroker`].
    #[must_use]
    pub fn permissions(&self) -> &PermissionBroker {
        &self.inner.permissions
    }

    /// Reference to the interactive [`FormBroker`].
    #[must_use]
    pub fn forms(&self) -> &FormBroker {
        &self.inner.forms
    }

    /// Creates a new session (or adopts an existing one when `input.id` already exists).
    pub fn create_session(&self, input: &SessionCreateInput) -> CoreResult<SessionInfo> {
        let fallback = self.inner.config.default_directory.display().to_string();
        let existed = input
            .id
            .as_deref()
            .and_then(|id| self.inner.db.get_session(id).ok().flatten())
            .is_some();
        let session = self.inner.db.create_session(input, &fallback)?;
        if !existed {
            self.inner.bus.publish(
                event_types::SESSION_CREATED,
                Some(&session.location.directory),
                serde_json::to_value(&session).unwrap_or(Value::Null),
            );
        }
        Ok(session)
    }

    /// Fetches one session by ID.
    pub fn get_session(&self, session_id: &str) -> CoreResult<SessionInfo> {
        self.inner
            .db
            .get_session(session_id)?
            .ok_or_else(|| CoreError::SessionNotFound(session_id.to_owned()))
    }

    /// Lists sessions matching `filter`.
    pub fn list_sessions(
        &self,
        filter: &SessionListFilter,
    ) -> CoreResult<(Vec<SessionInfo>, bool)> {
        Ok(self.inner.db.list_sessions_full(filter)?)
    }

    /// Updates mutable session attributes (`title`, `metadata`, `permissions`, `archived`).
    pub fn update_session(
        &self,
        session_id: &str,
        patch: &SessionUpdateInput,
    ) -> CoreResult<SessionInfo> {
        let updated = self
            .inner
            .db
            .update_session(session_id, patch)
            .map_err(map_db_err)?;
        let dir = Some(updated.location.directory.as_str());
        if let Some(title) = &patch.title
            && !title.trim().is_empty()
        {
            self.inner.bus.publish(
                event_types::SESSION_RENAMED,
                dir,
                json!({ "sessionID": session_id, "title": title.trim() }),
            );
        }
        if let Some(meta) = &patch.metadata {
            self.inner.bus.publish(
                event_types::SESSION_METADATA_UPDATED,
                dir,
                json!({ "sessionID": session_id, "metadata": meta }),
            );
        }
        if let Some(perms) = &patch.permissions {
            self.inner.bus.publish(
                event_types::SESSION_PERMISSIONS,
                dir,
                json!({ "sessionID": session_id, "permissions": perms }),
            );
        }
        if let Some(archived) = patch.archived {
            let ev = if archived {
                event_types::SESSION_ARCHIVED
            } else {
                event_types::SESSION_UNARCHIVED
            };
            self.inner
                .bus
                .publish(ev, dir, json!({ "sessionID": session_id }));
        }
        Ok(updated)
    }

    /// Switches the active agent on a session and records a durable `agent-switched` marker.
    pub fn switch_agent(&self, session_id: &str, agent_id: &str) -> CoreResult<()> {
        if self.inner.agents.get(agent_id).is_none() {
            return Err(CoreError::AgentNotFound(agent_id.to_owned()));
        }
        let session = self.get_session(session_id)?;
        let prev = self
            .inner
            .db
            .set_session_agent(session_id, agent_id)
            .map_err(map_db_err)?;
        let marker = SessionMessage::AgentSwitched {
            id: generate_ascending_message_id(),
            session_id: session_id.to_owned(),
            agent: agent_id.to_owned(),
            previous: prev.clone(),
            metadata: None,
            time: CreatedTime {
                created: now_millis(),
            },
        };
        let _ = self.inner.db.append_message(session_id, &marker);
        self.inner.bus.publish(
            event_types::SESSION_AGENT_SELECTED,
            Some(&session.location.directory),
            json!({ "sessionID": session_id, "agent": agent_id, "previous": prev }),
        );
        Ok(())
    }

    /// Switches the active model on a session and records a durable `model-switched` marker.
    pub fn switch_model(&self, session_id: &str, model: &ModelRef) -> CoreResult<()> {
        let session = self.get_session(session_id)?;
        let prev = self
            .inner
            .db
            .set_session_model(session_id, model)
            .map_err(map_db_err)?;
        let marker = SessionMessage::ModelSwitched {
            id: generate_ascending_message_id(),
            session_id: session_id.to_owned(),
            model: model.clone(),
            previous: prev.clone(),
            metadata: None,
            time: CreatedTime {
                created: now_millis(),
            },
        };
        let _ = self.inner.db.append_message(session_id, &marker);
        self.inner.bus.publish(
            event_types::SESSION_MODEL_SELECTED,
            Some(&session.location.directory),
            json!({ "sessionID": session_id, "model": model, "previous": prev }),
        );
        Ok(())
    }

    /// Marks the viewer's observed idle watermark.
    pub fn mark_viewed(&self, session_id: &str, idle: i64) -> CoreResult<()> {
        let session = self.get_session(session_id)?;
        self.inner
            .db
            .mark_session_viewed(session_id, idle)
            .map_err(map_db_err)?;
        self.inner.bus.publish(
            event_types::SESSION_VIEWED,
            Some(&session.location.directory),
            json!({ "sessionID": session_id, "idle": idle }),
        );
        Ok(())
    }

    /// Deletes a session (interrupting any active drain first).
    pub async fn remove_session(&self, session_id: &str) -> CoreResult<()> {
        let session = self.get_session(session_id)?;
        let _ = self.interrupt(session_id).await;
        self.inner.db.remove_session(session_id)?;
        self.inner.bus.publish(
            event_types::SESSION_DELETED,
            Some(&session.location.directory),
            json!({ "sessionID": session_id }),
        );
        Ok(())
    }

    /// Returns the IDs of all sessions currently actively draining in this process.
    pub async fn active_sessions(&self) -> Vec<String> {
        let guard = self.inner.active.lock().await;
        guard.keys().cloned().collect()
    }

    /// Returns whether `session_id` currently has an active drain loop in this process.
    pub async fn is_active(&self, session_id: &str) -> bool {
        let guard = self.inner.active.lock().await;
        guard.contains_key(session_id)
    }

    /// Stages (or moves) a reversible rollback boundary at `input.message_id`, restoring workspace
    /// files captured by shadow-Git snapshots unless `input.files == Some(false)`.
    pub async fn revert_stage(
        &self,
        session_id: &str,
        input: SessionRevertStageInput,
    ) -> CoreResult<SessionRevert> {
        let session = self.get_session(session_id)?;
        if self.is_active(session_id).await {
            return Err(CoreError::SessionBusy(session_id.to_owned()));
        }

        let next_files = self
            .inner
            .db
            .plan_revert_files(session_id, &input.message_id)
            .map_err(map_db_err)?;
        let apply_files = input.files.unwrap_or(true);

        let snapshots = self.inner.snapshots.clone();
        let project_id = session.project_id.clone();
        let cwd = PathBuf::from(&session.location.directory);
        let prior_revert = session.revert.clone();
        let next_files_clone = next_files.clone();

        let (original_snapshot, diff_files) = tokio::task::spawn_blocking(move || {
            let original = prior_revert
                .as_ref()
                .and_then(|r| r.snapshot.clone())
                .or_else(|| match snapshots.capture(&project_id, &cwd) {
                    Ok(snap) => snap,
                    Err(err) => {
                        warn!(error = %err, "failed to capture pre-revert workspace snapshot");
                        None
                    }
                });

            let mut restore_map: BTreeMap<String, String> = BTreeMap::new();
            if let Some(ref orig) = original
                && let Some(ref prior) = prior_revert
            {
                for file in prior.files.as_deref().unwrap_or_default() {
                    restore_map.insert(file.file.clone(), orig.clone());
                }
            }
            if apply_files {
                for (file, start_tree) in &next_files_clone {
                    restore_map.insert(file.clone(), start_tree.clone());
                }
            }
            if !restore_map.is_empty()
                && let Err(err) = snapshots.restore_files(&project_id, &cwd, &restore_map)
            {
                warn!(error = %err, "failed to restore workspace files during revert.stage");
            }

            let paths: Vec<String> = if apply_files {
                next_files_clone.keys().cloned().collect()
            } else {
                Vec::new()
            };
            let diffs = if let Some(ref orig) = original
                && !paths.is_empty()
            {
                let after = snapshots
                    .capture(&project_id, &cwd)
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| orig.clone());
                snapshots
                    .diff_trees(&project_id, &cwd, orig, &after, &paths)
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            (original, diffs)
        })
        .await
        .map_err(|err| CoreError::InvalidRequest(format!("snapshot task failed: {err}")))?;

        let revert = SessionRevert {
            message_id: input.message_id,
            part_id: None,
            snapshot: original_snapshot,
            files: Some(diff_files),
        };
        let _ = self
            .inner
            .db
            .set_session_revert(session_id, Some(&revert))
            .map_err(map_db_err)?;
        self.inner.bus.publish(
            event_types::SESSION_REVERT_STAGED,
            Some(&session.location.directory),
            json!({
                "sessionID": session_id,
                "revert": revert,
            }),
        );
        Ok(revert)
    }

    /// Clears a staged revert (redo), restoring any reverted workspace files back to the
    /// pre-revert snapshot and resuming queued work if present.
    pub async fn revert_clear(&self, session_id: &str) -> CoreResult<()> {
        let session = self.get_session(session_id)?;
        if self.is_active(session_id).await {
            return Err(CoreError::SessionBusy(session_id.to_owned()));
        }
        let Some(revert) = session.revert else {
            return Ok(());
        };

        if let Some(original) = revert.snapshot
            && let Some(files) = revert.files
            && !files.is_empty()
        {
            let snapshots = self.inner.snapshots.clone();
            let project_id = session.project_id.clone();
            let cwd = PathBuf::from(&session.location.directory);
            let restore_map: BTreeMap<String, String> = files
                .into_iter()
                .map(|f| (f.file, original.clone()))
                .collect();
            let _ = tokio::task::spawn_blocking(move || {
                if let Err(err) = snapshots.restore_files(&project_id, &cwd, &restore_map) {
                    warn!(error = %err, "failed to restore workspace files during revert.clear");
                }
            })
            .await;
        }

        let _ = self
            .inner
            .db
            .set_session_revert(session_id, None)
            .map_err(map_db_err)?;
        self.inner.bus.publish(
            event_types::SESSION_REVERT_CLEARED,
            Some(&session.location.directory),
            json!({ "sessionID": session_id }),
        );
        if !self
            .inner
            .db
            .list_inbox(session_id)
            .unwrap_or_default()
            .is_empty()
        {
            self.wake(session_id).await;
        }
        Ok(())
    }

    /// Permanently commits a staged revert: truncates messages at or after the staged boundary,
    /// drops hidden pending inputs, and detaches any upstream native CLI session ID so the next
    /// prompt continues from the surviving history in a fresh upstream thread.
    pub async fn revert_commit(&self, session_id: &str) -> CoreResult<()> {
        let session = self.get_session(session_id)?;
        if self.is_active(session_id).await {
            return Err(CoreError::SessionBusy(session_id.to_owned()));
        }
        let Some(committed) = self
            .inner
            .db
            .commit_session_revert(session_id)
            .map_err(map_db_err)?
        else {
            return Ok(());
        };
        let dir = Some(session.location.directory.as_str());
        self.inner.bus.publish(
            event_types::SESSION_REVERT_COMMITTED,
            dir,
            json!({
                "sessionID": session_id,
                "to": committed.boundary_message_id,
            }),
        );
        if let Some(meta) = committed.metadata {
            self.inner.bus.publish(
                event_types::SESSION_METADATA_UPDATED,
                dir,
                json!({
                    "sessionID": session_id,
                    "metadata": meta,
                }),
            );
        }
        Ok(())
    }

    /// Forks a session by copying projected history before `before` (or full active history when
    /// omitted) into a new independent session with detached upstream native CLI state.
    pub fn fork_session(
        &self,
        source_session_id: &str,
        before: Option<&str>,
    ) -> CoreResult<SessionInfo> {
        let forked = self
            .inner
            .db
            .fork_session(source_session_id, before)
            .map_err(map_db_err)?;
        self.inner.bus.publish(
            event_types::SESSION_CREATED,
            Some(&forked.location.directory),
            serde_json::to_value(&forked).unwrap_or(Value::Null),
        );
        Ok(forked)
    }

    /// Computes structured per-turn diffs from recorded shadow-Git snapshots.
    ///
    /// Returns `Ok(None)` only when neither `from` nor `to` was specified AND no recorded
    /// snapshot exists (signaling callers to fall back to working-tree `vcs_diff`).
    pub async fn session_diff(
        &self,
        session_id: &str,
        from: Option<&str>,
        to: Option<&str>,
        context: Option<u32>,
    ) -> CoreResult<Option<Vec<FileDiffInfo>>> {
        let session = self.get_session(session_id)?;
        let range = self
            .inner
            .db
            .resolve_turn_snapshot_range(session_id, from, to)
            .map_err(map_db_err)?;
        let Some(range) = range else {
            if from.is_some() || to.is_some() {
                return Ok(Some(Vec::new()));
            }
            return Ok(None);
        };
        let snapshots = self.inner.snapshots.clone();
        let project_id = session.project_id.clone();
        let cwd = PathBuf::from(&session.location.directory);
        let diffs = tokio::task::spawn_blocking(move || {
            let end_tree = match range.end_tree {
                Some(end) => Some(end),
                None => snapshots.capture(&project_id, &cwd).ok().flatten(),
            };
            let Some(end_tree) = end_tree else {
                return Vec::new();
            };
            if range.start_tree == end_tree {
                return Vec::new();
            }
            snapshots
                .diff_trees_with_context(
                    &project_id,
                    &cwd,
                    &range.start_tree,
                    &end_tree,
                    &range.files,
                    context,
                )
                .unwrap_or_default()
        })
        .await
        .unwrap_or_default();
        Ok(Some(diffs))
    }

    /// Resolves the effective model for `session` (`session.model -> agent.model -> default`).
    #[must_use]
    pub fn resolve_effective_model(&self, session: &SessionInfo) -> Option<ModelRef> {
        session
            .model
            .clone()
            .or_else(|| {
                session
                    .agent
                    .as_deref()
                    .and_then(|id| self.inner.agents.get(id))
                    .and_then(|agent| agent.model.clone())
            })
            .or_else(|| self.inner.providers.default_model())
    }

    /// Returns the native CLI engine backing `session`'s active model, if any.
    #[must_use]
    pub fn native_engine_for_session(
        &self,
        session: &SessionInfo,
    ) -> Option<pigu_schema::session::ExternalSourceApp> {
        let model = self.resolve_effective_model(session)?;
        self.inner
            .providers
            .resolve_native_engine(&model)
            .map(|(engine, _)| engine)
    }

    /// Returns whether `session`'s active model is a native CLI engine that directly handles
    /// slash command `command` (such as `compact`, `init`, `review`, `goal`, or `plan`).
    #[must_use]
    pub fn supports_native_slash_command(&self, session: &SessionInfo, command: &str) -> bool {
        let Some(engine) = self.native_engine_for_session(session) else {
            return false;
        };
        supports_native_slash_command(
            engine,
            command,
            &self.inner.config.home_dir,
            Some(std::path::Path::new(&session.location.directory)),
        )
    }

    /// Admits a durable user prompt into `session_inbox` BEFORE scheduling advisory execution wake,
    /// returning the durable [`SessionInboxItem`].
    pub async fn prompt_item(
        &self,
        session_id: &str,
        input: SessionPromptInput,
    ) -> CoreResult<SessionInboxItem> {
        let session = self.get_session(session_id)?;
        if session.revert.is_some() {
            self.revert_commit(session_id).await?;
        }
        let payload = json!({
            "text": input.text,
            "files": input.files,
            "skills": input.skills,
            "metadata": input.metadata,
        });
        let outcome = self
            .inner
            .db
            .enqueue_inbox(session_id, input.id, "user", &payload, input.delivery)
            .map_err(map_db_err)?;

        let item = match outcome {
            EnqueueInboxOutcome::Enqueued(item) => {
                self.inner.bus.publish(
                    event_types::SESSION_INBOX_ENQUEUED,
                    Some(&session.location.directory),
                    json!({
                        "sessionID": session_id,
                        "inboxID": item.id,
                        "item": item,
                    }),
                );
                item
            }
            EnqueueInboxOutcome::AlreadyPending(item) => item,
            EnqueueInboxOutcome::AlreadyDelivered { id } => {
                return Ok(SessionInboxItem {
                    id,
                    session_id: session_id.to_owned(),
                    item_type: "user".to_owned(),
                    payload,
                    delivery: input.delivery,
                    time: CreatedTime {
                        created: now_millis(),
                    },
                });
            }
        };

        if input.resume {
            self.wake(session_id).await;
        }
        Ok(item)
    }

    /// Admits a durable user prompt into `session_inbox` BEFORE scheduling advisory execution wake.
    pub async fn prompt(&self, session_id: &str, input: SessionPromptInput) -> CoreResult<String> {
        Ok(self.prompt_item(session_id, input).await?.id)
    }

    /// Admits a durable synthetic input item into `session_inbox`, returning the durable item.
    pub async fn synthetic_item(
        &self,
        session_id: &str,
        input: SessionSyntheticInput,
    ) -> CoreResult<SessionInboxItem> {
        let session = self.get_session(session_id)?;
        let payload = json!({
            "text": input.text,
            "description": input.description,
            "metadata": input.metadata,
        });
        let outcome = self
            .inner
            .db
            .enqueue_inbox(session_id, input.id, "synthetic", &payload, input.delivery)
            .map_err(map_db_err)?;

        let item = match outcome {
            EnqueueInboxOutcome::Enqueued(item) => {
                self.inner.bus.publish(
                    event_types::SESSION_INBOX_ENQUEUED,
                    Some(&session.location.directory),
                    json!({
                        "sessionID": session_id,
                        "inboxID": item.id,
                        "item": item,
                    }),
                );
                item
            }
            EnqueueInboxOutcome::AlreadyPending(item) => item,
            EnqueueInboxOutcome::AlreadyDelivered { id } => {
                return Ok(SessionInboxItem {
                    id,
                    session_id: session_id.to_owned(),
                    item_type: "synthetic".to_owned(),
                    payload,
                    delivery: input.delivery,
                    time: CreatedTime {
                        created: now_millis(),
                    },
                });
            }
        };

        if input.resume && self.get_session(session_id)?.revert.is_none() {
            self.wake(session_id).await;
        }
        Ok(item)
    }

    /// Admits a durable synthetic input item into `session_inbox`.
    pub async fn synthetic(
        &self,
        session_id: &str,
        input: SessionSyntheticInput,
    ) -> CoreResult<String> {
        Ok(self.synthetic_item(session_id, input).await?.id)
    }

    /// Admits a manual context compaction control item into `session_inbox` and wakes execution,
    /// returning the durable [`SessionInboxItem`].
    pub async fn compact_item(
        &self,
        session_id: &str,
        input: SessionCompactInput,
    ) -> CoreResult<SessionInboxItem> {
        let session = self.get_session(session_id)?;
        if session.revert.is_some() {
            self.revert_commit(session_id).await?;
        }
        let outcome = self
            .inner
            .db
            .enqueue_inbox(
                session_id,
                input.id,
                "compaction",
                &json!({}),
                input.delivery,
            )
            .map_err(map_db_err)?;
        let item = match outcome {
            EnqueueInboxOutcome::Enqueued(item) => {
                self.inner.bus.publish(
                    event_types::SESSION_INBOX_ENQUEUED,
                    Some(&session.location.directory),
                    json!({
                        "sessionID": session_id,
                        "inboxID": item.id,
                        "item": item,
                    }),
                );
                item
            }
            EnqueueInboxOutcome::AlreadyPending(item) => item,
            EnqueueInboxOutcome::AlreadyDelivered { id } => SessionInboxItem {
                id,
                session_id: session_id.to_owned(),
                item_type: "compaction".to_owned(),
                payload: json!({}),
                delivery: input.delivery,
                time: CreatedTime {
                    created: now_millis(),
                },
            },
        };
        self.wake(session_id).await;
        Ok(item)
    }

    /// Admits a manual context compaction control item into `session_inbox` and wakes execution.
    pub async fn compact(
        &self,
        session_id: &str,
        input: SessionCompactInput,
    ) -> CoreResult<String> {
        Ok(self.compact_item(session_id, input).await?.id)
    }

    /// Lists unconsumed durable inbox items for `session_id`.
    pub fn list_inbox(&self, session_id: &str) -> CoreResult<Vec<SessionInboxItem>> {
        self.inner.db.list_inbox(session_id).map_err(map_db_err)
    }

    /// Cancels a pending inbox item before delivery.
    pub fn cancel_inbox(&self, session_id: &str, inbox_id: &str) -> CoreResult<()> {
        let session = self.get_session(session_id)?;
        let removed = self
            .inner
            .db
            .cancel_inbox_item(session_id, inbox_id)
            .map_err(map_db_err)?;
        if removed {
            self.inner.bus.publish(
                event_types::SESSION_INBOX_CANCELLED,
                Some(&session.location.directory),
                json!({ "sessionID": session_id, "inboxID": inbox_id }),
            );
        }
        Ok(())
    }

    /// Changes delivery mode (`steer` <-> `queue`) of a pending inbox item.
    pub fn update_inbox_delivery(
        &self,
        session_id: &str,
        inbox_id: &str,
        delivery: InboxDelivery,
    ) -> CoreResult<()> {
        let session = self.get_session(session_id)?;
        self.inner
            .db
            .update_inbox_delivery(session_id, inbox_id, delivery)
            .map_err(map_db_err)?;
        self.inner.bus.publish(
            event_types::SESSION_INBOX_DELIVERY_CHANGED,
            Some(&session.location.directory),
            json!({ "sessionID": session_id, "inboxID": inbox_id, "delivery": delivery }),
        );
        Ok(())
    }

    /// Lists messages for `session_id` with pagination.
    pub fn list_messages(
        &self,
        session_id: &str,
        limit: usize,
        offset: usize,
        descending: bool,
    ) -> CoreResult<(Vec<SessionMessage>, bool)> {
        self.inner
            .db
            .list_messages(session_id, limit, offset, descending)
            .map_err(map_db_err)
    }

    /// Lists messages for `session_id` with keyset cursor or offset pagination.
    pub fn list_messages_with_cursor(
        &self,
        session_id: &str,
        limit: usize,
        offset: usize,
        descending: bool,
        anchor_message_id: Option<&str>,
        direction: Option<&str>,
    ) -> CoreResult<(Vec<SessionMessage>, bool)> {
        self.inner
            .db
            .list_messages_with_cursor(
                session_id,
                limit,
                offset,
                descending,
                anchor_message_id,
                direction,
            )
            .map_err(map_db_err)
    }

    /// Fetches one message by ID.
    pub fn get_message(&self, session_id: &str, message_id: &str) -> CoreResult<SessionMessage> {
        self.inner
            .db
            .get_message(session_id, message_id)
            .map_err(map_db_err)?
            .ok_or_else(|| CoreError::MessageNotFound(message_id.to_owned()))
    }

    /// Returns the active context window (post-compaction) for `session_id`.
    pub fn load_context(&self, session_id: &str) -> CoreResult<Vec<SessionMessage>> {
        self.inner
            .db
            .load_session_context(session_id)
            .map_err(map_db_err)
    }

    /// Schedules an advisory process-local drain for `session_id` (coalescing concurrent wakes).
    pub async fn wake(&self, session_id: &str) {
        if self.inner.shutting_down.load(Ordering::Relaxed) {
            return;
        }
        let mut guard = self.inner.active.lock().await;
        if let Some(running) = guard.get(session_id) {
            running.pending_rewake.store(true, Ordering::SeqCst);
            return;
        }

        let cancel = CancellationToken::new();
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let done = Arc::new(Notify::new());
        let pending_rewake = Arc::new(AtomicBool::new(false));

        guard.insert(
            session_id.to_owned(),
            ActiveDrain {
                cancel: cancel.clone(),
                shutdown_flag: Arc::clone(&shutdown_flag),
                done: Arc::clone(&done),
                pending_rewake: Arc::clone(&pending_rewake),
            },
        );
        drop(guard);

        let engine = self.clone();
        let sid = session_id.to_owned();
        tokio::spawn(async move {
            engine
                .run_session_drain(sid, cancel, shutdown_flag, done, pending_rewake)
                .await;
        });
    }

    /// Joins an active drain for `session_id` and resolves once it returns to idle.
    pub async fn wait(&self, session_id: &str) -> CoreResult<()> {
        let _ = self.get_session(session_id)?;
        let notified = {
            let guard = self.inner.active.lock().await;
            guard.get(session_id).map(|a| Arc::clone(&a.done))
        };
        if let Some(notify) = notified {
            notify.notified().await;
        }
        Ok(())
    }

    /// Interrupts an active drain for `session_id` (no-op if idle; rejects unknown sessions).
    pub async fn interrupt(&self, session_id: &str) -> CoreResult<()> {
        let _ = self.get_session(session_id)?;
        let cancel_tok = {
            let guard = self.inner.active.lock().await;
            guard.get(session_id).map(|a| a.cancel.clone())
        };
        if let Some(tok) = cancel_tok {
            tok.cancel();
        }
        Ok(())
    }

    /// Resumes any unfinished top-level sessions whose execution claim survived an unexpected restart.
    pub async fn recover_claimed_sessions(&self) -> Vec<String> {
        let Ok(claimed) = self
            .inner
            .db
            .list_claimed_top_level_sessions(MAX_RECOVERY_ATTEMPTS)
        else {
            return Vec::new();
        };
        for sid in &claimed {
            self.wake(sid).await;
        }
        claimed
    }

    /// Gracefully shuts down active drains, preserving write-ahead execution claims for next startup.
    pub async fn shutdown(&self) {
        self.inner.shutting_down.store(true, Ordering::SeqCst);
        let drains: Vec<(CancellationToken, Arc<AtomicBool>)> = {
            let guard = self.inner.active.lock().await;
            guard
                .values()
                .map(|a| (a.cancel.clone(), Arc::clone(&a.shutdown_flag)))
                .collect()
        };
        for (cancel, flag) in drains {
            flag.store(true, Ordering::SeqCst);
            cancel.cancel();
        }
        self.inner.tools.mcp().shutdown_all().await;
    }

    /// Executes a direct user shell command (`POST /api/session/{id}/shell`) and records it in history.
    pub async fn run_direct_shell(
        &self,
        session_id: &str,
        id: Option<String>,
        command: String,
    ) -> CoreResult<SessionMessage> {
        let session = self.get_session(session_id)?;
        let ctx = self.build_tool_context(&session, CancellationToken::new());
        let output = self
            .inner
            .tools
            .execute("shell", json!({ "command": command }), &ctx)
            .await?;
        let exit_code = output
            .metadata
            .as_ref()
            .and_then(|m| m.get("exitCode"))
            .and_then(Value::as_i64)
            .and_then(|c| i32::try_from(c).ok());
        let now = now_millis();
        let msg = SessionMessage::Shell {
            id: id.unwrap_or_else(generate_ascending_message_id),
            session_id: session_id.to_owned(),
            shell_id: Some(format!("shl_{}", Uuid::new_v4().simple())),
            command,
            status: Some("completed".to_owned()),
            output: Value::String(output.as_combined_text()),
            exit_code,
            metadata: None,
            time: ShellTime {
                created: now,
                completed: Some(now),
            },
        };
        self.inner.db.append_message(session_id, &msg)?;
        Ok(msg)
    }

    async fn run_session_drain(
        self,
        session_id: String,
        cancel: CancellationToken,
        shutdown_flag: Arc<AtomicBool>,
        done: Arc<Notify>,
        pending_rewake: Arc<AtomicBool>,
    ) {
        let Ok(initial_session) = self.get_session(&session_id) else {
            self.finish_coordinator_entry(&session_id, &done).await;
            return;
        };
        let dir = initial_session.location.directory.clone();

        if let Err(err) = self.inner.db.claim_session_execution(&session_id) {
            warn!(session_id = %session_id, error = %err, "failed to claim session execution");
            self.finish_coordinator_entry(&session_id, &done).await;
            return;
        }
        self.inner.bus.publish(
            event_types::SESSION_EXECUTION_STARTED,
            Some(&dir),
            json!({ "sessionID": session_id }),
        );

        let mut steps_used: u32 = 0;
        let mut continue_after_tools = false;
        let mut mid_stream_continuations: u32 = 0;
        let mut final_outcome = SessionOutcome::Succeeded;
        let mut final_error: Option<SessionError> = None;

        loop {
            if cancel.is_cancelled() {
                final_outcome = SessionOutcome::Interrupted;
                break;
            }

            let Ok(session) = self.get_session(&session_id) else {
                break;
            };
            let agent = session
                .agent
                .as_deref()
                .and_then(|id| self.inner.agents.get(id))
                .unwrap_or_else(|| self.inner.agents.default_agent());
            let max_steps = agent.steps.unwrap_or(DEFAULT_MAX_STEPS);

            // 1. Promote durable inbox items according to Session Core delivery rules.
            let inbox = self.inner.db.list_inbox(&session_id).unwrap_or_default();
            let mut promoted_user_input = false;
            let mut ran_control_only = false;

            // Priority A: steered compaction items first (before any steered move).
            let steered_compactions: Vec<SessionInboxItem> = inbox
                .iter()
                .filter(|item| item.delivery == InboxDelivery::Steer)
                .take_while(|item| item.item_type != "move")
                .filter(|item| item.item_type == "compaction")
                .cloned()
                .collect();

            for item in steered_compactions {
                if self
                    .inner
                    .db
                    .deliver_inbox_item(&session_id, &item.id, None)
                    .unwrap_or(false)
                {
                    self.inner.bus.publish(
                        event_types::SESSION_INBOX_DELIVERED,
                        Some(&session.location.directory),
                        json!({ "sessionID": session_id, "inboxID": item.id }),
                    );
                    if let Err(err) = self
                        .run_compaction(&session, Some(&item.id), "manual", cancel.clone())
                        .await
                    {
                        final_outcome = SessionOutcome::Failed;
                        final_error = Some(core_error_to_session_error(&err));
                        break;
                    }
                    ran_control_only = true;
                }
            }
            if final_outcome != SessionOutcome::Succeeded {
                break;
            }

            // Priority B: other steered user / synthetic inputs in enqueue order.
            let steered_inputs: Vec<SessionInboxItem> = inbox
                .iter()
                .filter(|item| {
                    item.delivery == InboxDelivery::Steer
                        && matches!(item.item_type.as_str(), "user" | "synthetic")
                })
                .cloned()
                .collect();
            for item in steered_inputs {
                if let Some(msg) = inbox_item_to_message(&item)
                    && self
                        .inner
                        .db
                        .deliver_inbox_item(&session_id, &item.id, Some(&msg))
                        .unwrap_or(false)
                {
                    self.inner.bus.publish(
                        event_types::SESSION_INBOX_DELIVERED,
                        Some(&session.location.directory),
                        json!({ "sessionID": session_id, "inboxID": item.id }),
                    );
                    promoted_user_input = true;
                }
            }

            // Priority C: at idle boundary (not mid-tool-chain and no steers), deliver AT MOST ONE queued item.
            if !promoted_user_input && !ran_control_only && !continue_after_tools {
                if let Some(queued) = inbox.iter().find(|i| i.delivery == InboxDelivery::Queue) {
                    if queued.item_type == "compaction" {
                        if self
                            .inner
                            .db
                            .deliver_inbox_item(&session_id, &queued.id, None)
                            .unwrap_or(false)
                        {
                            self.inner.bus.publish(
                                event_types::SESSION_INBOX_DELIVERED,
                                Some(&session.location.directory),
                                json!({ "sessionID": session_id, "inboxID": queued.id }),
                            );
                            if let Err(err) = self
                                .run_compaction(
                                    &session,
                                    Some(&queued.id),
                                    "manual",
                                    cancel.clone(),
                                )
                                .await
                            {
                                final_outcome = SessionOutcome::Failed;
                                final_error = Some(core_error_to_session_error(&err));
                                break;
                            }
                            continue;
                        }
                    } else if let Some(msg) = inbox_item_to_message(queued)
                        && self
                            .inner
                            .db
                            .deliver_inbox_item(&session_id, &queued.id, Some(&msg))
                            .unwrap_or(false)
                    {
                        self.inner.bus.publish(
                            event_types::SESSION_INBOX_DELIVERED,
                            Some(&session.location.directory),
                            json!({ "sessionID": session_id, "inboxID": queued.id }),
                        );
                        promoted_user_input = true;
                    }
                }
            }

            // Reset step allowance once when new user/synthetic input is promoted.
            if promoted_user_input {
                steps_used = 0;
                mid_stream_continuations = 0;
                // Auto-populate session title from first prompt when unset.
                if session.title.is_none()
                    && let Ok(ctx_msgs) = self.inner.db.load_session_context(&session_id)
                    && let Some(first_text) = ctx_msgs.iter().find_map(|m| match m {
                        SessionMessage::User { text, .. } if !text.trim().is_empty() => {
                            Some(text.trim())
                        }
                        _ => None,
                    })
                {
                    let title: String = first_text.chars().take(60).collect();
                    let _ = self.update_session(
                        &session_id,
                        &SessionUpdateInput {
                            title: Some(title),
                            ..SessionUpdateInput::default()
                        },
                    );
                }
            }

            if !promoted_user_input && !continue_after_tools {
                if pending_rewake.swap(false, Ordering::SeqCst)
                    && self
                        .inner
                        .db
                        .list_inbox(&session_id)
                        .is_ok_and(|items| !items.is_empty())
                {
                    continue;
                }
                break;
            }
            if steps_used >= max_steps {
                debug!(session_id = %session_id, max_steps, "step allowance reached");
                break;
            }

            // 2. Execute ONE explicit LLM step from reloaded SQLite history.
            steps_used += 1;
            let allow_mid_stream_continue = mid_stream_continuations < MAX_MID_STREAM_CONTINUATIONS;
            match self
                .execute_single_step(&session, &agent, allow_mid_stream_continue, cancel.clone())
                .await
            {
                Ok(StepOutcome::ContinueWithToolResults) => {
                    continue_after_tools = true;
                    mid_stream_continuations = 0;
                }
                Ok(StepOutcome::ContinueAfterIncompleteStream) => {
                    mid_stream_continuations += 1;
                    continue_after_tools = true;
                }
                Ok(StepOutcome::Done) => {
                    continue_after_tools = false;
                    mid_stream_continuations = 0;
                }
                Err(CoreError::Provider(pigu_providers::ProviderError::Cancelled)) => {
                    final_outcome = SessionOutcome::Interrupted;
                    break;
                }
                Err(err) => {
                    final_outcome = SessionOutcome::Failed;
                    final_error = Some(core_error_to_session_error(&err));
                    break;
                }
            }
        }

        // 3. Finalize claim & publish execution lifecycle event.
        if shutdown_flag.load(Ordering::SeqCst) {
            // Preserve claim and skip Idle marker so next startup resumes seamlessly.
            self.inner.bus.publish(
                event_types::SESSION_EXECUTION_INTERRUPTED,
                Some(&dir),
                json!({ "sessionID": session_id, "reason": "shutdown" }),
            );
        } else {
            let idle_msg = SessionMessage::Idle {
                id: generate_ascending_message_id(),
                session_id: session_id.clone(),
                outcome: final_outcome,
                error: final_error.clone(),
                metadata: None,
                time: CreatedTime {
                    created: now_millis(),
                },
            };
            let _ = self.inner.db.append_message(&session_id, &idle_msg);
            let _ = self
                .inner
                .db
                .release_session_execution(&session_id, final_outcome);

            match final_outcome {
                SessionOutcome::Succeeded => {
                    self.inner.bus.publish(
                        event_types::SESSION_EXECUTION_SUCCEEDED,
                        Some(&dir),
                        json!({ "sessionID": session_id }),
                    );
                }
                SessionOutcome::Failed => {
                    self.inner.bus.publish(
                        event_types::SESSION_EXECUTION_FAILED,
                        Some(&dir),
                        json!({ "sessionID": session_id, "error": final_error }),
                    );
                }
                SessionOutcome::Interrupted => {
                    self.inner.bus.publish(
                        event_types::SESSION_EXECUTION_INTERRUPTED,
                        Some(&dir),
                        json!({ "sessionID": session_id, "reason": "user" }),
                    );
                }
            }
        }

        self.finish_coordinator_entry(&session_id, &done).await;
    }

    async fn finish_coordinator_entry(&self, session_id: &str, done: &Arc<Notify>) {
        {
            let mut guard = self.inner.active.lock().await;
            guard.remove(session_id);
        }
        done.notify_waiters();
    }

    async fn execute_single_step(
        &self,
        session: &SessionInfo,
        agent: &pigu_schema::provider::AgentInfo,
        allow_mid_stream_continue: bool,
        cancel: CancellationToken,
    ) -> CoreResult<StepOutcome> {
        let model = session
            .model
            .clone()
            .or_else(|| agent.model.clone())
            .or_else(|| self.inner.providers.default_model())
            .ok_or_else(|| {
                CoreError::NoModelConfigured(
                    "configure a cloud API key in ~/.config/pigu/pigu.json or install a native CLI engine"
                        .to_owned(),
                )
            })?;
        let provider = self.inner.providers.resolve_provider(&model)?;

        let context_messages = self.inner.db.load_session_context(&session.id)?;
        let workspace_dir = PathBuf::from(&session.location.directory);
        let skill_cfg = self.inner.skill_config.clone();
        let chat_messages = tokio::task::spawn_blocking(move || {
            build_chat_history(&context_messages, &workspace_dir, &skill_cfg)
        })
        .await
        .unwrap_or_default();
        let tool_ctx = self.build_tool_context(session, cancel.clone());
        let collab_mode = resolve_collaboration_mode(session);
        let (enable_subagent, enable_swarm) = collab_mode.tool_flags();
        let tool_defs: Vec<_> = self
            .inner
            .tools
            .definitions_for(&tool_ctx)
            .await
            .into_iter()
            .filter(|def| {
                if matches!(
                    def.name.as_str(),
                    "subagent" | "subagent_create" | "subagent_list"
                ) {
                    return enable_subagent;
                }
                if matches!(
                    def.name.as_str(),
                    "swarm_manage" | "swarm_post" | "swarm_task"
                ) {
                    return enable_swarm;
                }
                true
            })
            .collect();

        let (system_blocks, native_context) = self.build_system_prompts(session, agent).await;
        let native_session_id = resolve_native_session_id(session);

        // When executing through a local native CLI engine (Codex, Claude, Antigravity, OpenCode,
        // DSH, etc.), acquire an ephemeral loopback Streamable-HTTP MCP Bridge lease so the CLI
        // can invoke Pigu's SubAgent (`subagent`, `subagent_create`, `subagent_list`), Team/Swarm
        // (`swarm_manage`, `swarm_post`, `swarm_task`), and workbench tools via natural language.
        let mut _mcp_lease = None;
        let mcp_bridge_cfg = if is_native_cli_model(&model) {
            let instructions =
                build_collaboration_instructions(collab_mode, &session.location.directory);
            let bridge_instructions = if instructions.is_empty() {
                "Pigu Workbench Built-in MCP: use memory_save / memory_list / memory_delete for cross-session memory, sandbox_preview for live HTML/React/SVG UI preview, and vscode_* / browser_* tools when available.".to_owned()
            } else {
                instructions.clone()
            };
            match self
                .inner
                .mcp_bridge
                .acquire_lease(McpBridgeLeaseSpec {
                    tool_ctx: tool_ctx.clone(),
                    enable_subagent,
                    enable_swarm,
                    instructions: bridge_instructions,
                })
                .await
            {
                Ok(lease) => {
                    let cfg = NativeMcpBridgeConfig {
                        mcp_url: lease.mcp_url().to_owned(),
                        instructions: (!instructions.is_empty()).then_some(instructions),
                        collaboration_mode: Some(collab_mode.as_str().to_owned()),
                    };
                    _mcp_lease = Some(lease);
                    Some(cfg)
                }
                Err(err) => {
                    warn!(error = %err, "failed to start Pigu Built-in MCP Bridge for native CLI");
                    None
                }
            }
        } else {
            None
        };

        let assistant_msg_id = generate_ascending_message_id();
        let step_started = now_millis();
        let dir = Some(session.location.directory.as_str());

        let step_start_snapshot = {
            let snapshots = self.inner.snapshots.clone();
            let project_id = session.project_id.clone();
            let cwd = PathBuf::from(&session.location.directory);
            tokio::task::spawn_blocking(move || match snapshots.capture(&project_id, &cwd) {
                Ok(snap) => snap,
                Err(err) => {
                    warn!(error = %err, "failed to capture pre-step workspace snapshot");
                    None
                }
            })
            .await
            .ok()
            .flatten()
        };

        let mut assistant_msg = SessionMessage::Assistant {
            id: assistant_msg_id.clone(),
            session_id: session.id.clone(),
            agent: agent.id.clone(),
            model: model.clone(),
            content: Vec::new(),
            snapshot: step_start_snapshot.as_ref().map(|start| {
                serde_json::to_value(StepSnapshot {
                    start: Some(start.clone()),
                    end: None,
                    files: None,
                })
                .unwrap_or(Value::Null)
            }),
            finish: None,
            raw_finish: None,
            native: None,
            error: None,
            retry: None,
            metadata: None,
            cost: 0.0,
            tokens: TokenUsage::default(),
            time: AssistantTime {
                created: step_started,
                streamed: None,
                completed: None,
            },
        };
        self.inner.db.append_message(&session.id, &assistant_msg)?;

        self.inner.bus.publish(
            event_types::SESSION_STEP_STARTED,
            dir,
            json!({
                "sessionID": session.id,
                "assistantMessageID": assistant_msg_id,
                "agent": agent.id,
                "model": model,
                "started": step_started,
            }),
        );

        let chat_req = ChatRequest {
            model: model.clone(),
            system: system_blocks,
            messages: chat_messages,
            tools: tool_defs,
            max_tokens: None,
            temperature: agent.temperature,
            cwd: PathBuf::from(&session.location.directory),
            session_id: session.id.clone(),
            native_session_id,
            mcp_bridge: mcp_bridge_cfg,
            native_context: is_native_cli_model(&model).then_some(native_context),
        };

        let mut text_acc = String::new();
        let mut text_started = false;
        let mut text_started_at = step_started;
        let mut text_ordinal: usize = 0;
        let mut reasoning_acc = String::new();
        let mut reasoning_started = false;
        let mut reasoning_started_at = step_started;
        let mut reasoning_ordinal: usize = 0;
        let mut streamed_blocks: Vec<AssistantContent> = Vec::new();
        let mut native_tool_indices: BTreeMap<String, usize> = BTreeMap::new();
        let mut pending_tools: Vec<(String, String, Value)> = Vec::new();
        let mut usage = TokenUsage::default();
        let mut finish_reason = "stop".to_owned();
        let mut discovered_native_sid: Option<String> = None;

        let mut attempt: u32 = 0;
        let mut timeout_attempts: u32 = 0;
        let mut announced_retry = false;
        loop {
            if announced_retry {
                // Re-emitting `session.step.started` with the same assistantMessageID clears
                // the transient retry banner in the SolidJS UI as soon as the retry launches.
                self.inner.bus.publish(
                    event_types::SESSION_STEP_STARTED,
                    dir,
                    json!({
                        "sessionID": session.id,
                        "assistantMessageID": assistant_msg_id,
                        "agent": agent.id,
                        "model": model,
                        "started": now_millis(),
                    }),
                );
                announced_retry = false;
            }

            let (chunk_tx, mut chunk_rx) = mpsc::channel(128);
            let cancel_stream = cancel.clone();
            let req_attempt = chat_req.clone();
            let prov_attempt = Arc::clone(&provider);
            let stream_task = tokio::spawn(async move {
                prov_attempt
                    .stream(req_attempt, chunk_tx, cancel_stream)
                    .await
            });

            let mut step_err: Option<pigu_providers::ProviderError> = None;

            while let Some(item) = chunk_rx.recv().await {
                match item {
                    Ok(StreamChunk::TextDelta(delta)) => {
                        if !text_started {
                            text_started = true;
                            text_started_at = now_millis();
                            self.inner.bus.publish(
                                event_types::SESSION_TEXT_STARTED,
                                dir,
                                json!({
                                    "sessionID": session.id,
                                    "assistantMessageID": assistant_msg_id,
                                    "ordinal": text_ordinal,
                                }),
                            );
                        }
                        text_acc.push_str(&delta);
                        self.inner.bus.publish(
                            event_types::SESSION_TEXT_DELTA,
                            dir,
                            json!({
                                "sessionID": session.id,
                                "assistantMessageID": assistant_msg_id,
                                "ordinal": text_ordinal,
                                "delta": delta,
                            }),
                        );
                    }
                    Ok(StreamChunk::ReasoningDelta(delta)) => {
                        if !reasoning_started {
                            reasoning_started = true;
                            reasoning_started_at = now_millis();
                            self.inner.bus.publish(
                                event_types::SESSION_REASONING_STARTED,
                                dir,
                                json!({
                                    "sessionID": session.id,
                                    "assistantMessageID": assistant_msg_id,
                                    "ordinal": reasoning_ordinal,
                                }),
                            );
                        }
                        reasoning_acc.push_str(&delta);
                        self.inner.bus.publish(
                            event_types::SESSION_REASONING_DELTA,
                            dir,
                            json!({
                                "sessionID": session.id,
                                "assistantMessageID": assistant_msg_id,
                                "ordinal": reasoning_ordinal,
                                "delta": delta,
                            }),
                        );
                    }
                    Ok(StreamChunk::ToolCall {
                        id,
                        name,
                        arguments,
                    }) => {
                        self.inner.bus.publish(
                            event_types::SESSION_TOOL_INPUT_STARTED,
                            dir,
                            json!({
                                "sessionID": session.id,
                                "assistantMessageID": assistant_msg_id,
                                "id": id,
                                "name": name,
                            }),
                        );
                        pending_tools.push((id, name, arguments));
                    }
                    Ok(StreamChunk::NativeToolStart {
                        id,
                        name,
                        input,
                        metadata,
                    }) => {
                        let now = now_millis();
                        if reasoning_started {
                            self.inner.bus.publish(
                                event_types::SESSION_REASONING_ENDED,
                                dir,
                                json!({
                                    "sessionID": session.id,
                                    "assistantMessageID": assistant_msg_id,
                                    "ordinal": reasoning_ordinal,
                                    "text": reasoning_acc,
                                }),
                            );
                            if !reasoning_acc.is_empty() {
                                streamed_blocks.push(AssistantContent::Reasoning {
                                    text: std::mem::take(&mut reasoning_acc),
                                    native: None,
                                    time: Some(ReasoningTime {
                                        created: reasoning_started_at,
                                        completed: Some(now),
                                    }),
                                    created: Some(reasoning_started_at),
                                    completed: Some(now),
                                });
                            }
                            reasoning_started = false;
                            reasoning_ordinal += 1;
                        }
                        if text_started {
                            self.inner.bus.publish(
                                event_types::SESSION_TEXT_ENDED,
                                dir,
                                json!({
                                    "sessionID": session.id,
                                    "assistantMessageID": assistant_msg_id,
                                    "ordinal": text_ordinal,
                                    "text": text_acc,
                                }),
                            );
                            if !text_acc.is_empty() {
                                streamed_blocks.push(AssistantContent::Text {
                                    text: std::mem::take(&mut text_acc),
                                    native: None,
                                    created: Some(text_started_at),
                                    completed: Some(now),
                                });
                            }
                            text_started = false;
                            text_ordinal += 1;
                        }

                        if let Some(&idx) = native_tool_indices.get(&id) {
                            if metadata.is_object() {
                                self.inner.bus.publish(
                                    event_types::SESSION_TOOL_PROGRESS,
                                    dir,
                                    json!({
                                        "sessionID": session.id,
                                        "assistantMessageID": assistant_msg_id,
                                        "id": id,
                                        "metadata": metadata,
                                    }),
                                );
                            }
                            if let Some(AssistantContent::Tool {
                                state:
                                    ToolCallState::Running {
                                        input: cur_input,
                                        metadata: cur_meta,
                                        ..
                                    },
                                ..
                            }) = streamed_blocks.get_mut(idx)
                            {
                                *cur_input = input;
                                if metadata.is_object() {
                                    *cur_meta = metadata;
                                }
                            }
                        } else {
                            let native_meta = json!({ "providerExecuted": true });
                            self.inner.bus.publish(
                                event_types::SESSION_TOOL_INPUT_STARTED,
                                dir,
                                json!({
                                    "sessionID": session.id,
                                    "assistantMessageID": assistant_msg_id,
                                    "id": id,
                                    "name": name,
                                }),
                            );
                            self.inner.bus.publish(
                                event_types::SESSION_TOOL_CALLED,
                                dir,
                                json!({
                                    "sessionID": session.id,
                                    "assistantMessageID": assistant_msg_id,
                                    "id": id,
                                    "name": name,
                                    "input": input,
                                    "executed": true,
                                    "native": native_meta,
                                }),
                            );
                            if metadata.is_object()
                                && !metadata.as_object().is_none_or(serde_json::Map::is_empty)
                            {
                                self.inner.bus.publish(
                                    event_types::SESSION_TOOL_PROGRESS,
                                    dir,
                                    json!({
                                        "sessionID": session.id,
                                        "assistantMessageID": assistant_msg_id,
                                        "id": id,
                                        "metadata": metadata,
                                    }),
                                );
                            }
                            let idx = streamed_blocks.len();
                            native_tool_indices.insert(id.clone(), idx);
                            streamed_blocks.push(AssistantContent::Tool {
                                id,
                                name,
                                executed: Some(true),
                                native: Some(native_meta),
                                state: ToolCallState::Running {
                                    input,
                                    metadata: if metadata.is_object() {
                                        metadata
                                    } else {
                                        json!({})
                                    },
                                    started: Some(now),
                                },
                                time: Some(ToolTime {
                                    created: now,
                                    ran: Some(now),
                                    completed: None,
                                }),
                            });
                        }
                    }
                    Ok(StreamChunk::NativeToolFinish {
                        id,
                        name,
                        input,
                        output,
                        metadata,
                        error,
                    }) => {
                        let now = now_millis();
                        let native_meta = json!({ "providerExecuted": true });
                        let idx = if let Some(&existing) = native_tool_indices.get(&id) {
                            existing
                        } else {
                            if reasoning_started {
                                self.inner.bus.publish(
                                    event_types::SESSION_REASONING_ENDED,
                                    dir,
                                    json!({
                                        "sessionID": session.id,
                                        "assistantMessageID": assistant_msg_id,
                                        "ordinal": reasoning_ordinal,
                                        "text": reasoning_acc,
                                    }),
                                );
                                if !reasoning_acc.is_empty() {
                                    streamed_blocks.push(AssistantContent::Reasoning {
                                        text: std::mem::take(&mut reasoning_acc),
                                        native: None,
                                        time: Some(ReasoningTime {
                                            created: reasoning_started_at,
                                            completed: Some(now),
                                        }),
                                        created: Some(reasoning_started_at),
                                        completed: Some(now),
                                    });
                                }
                                reasoning_started = false;
                                reasoning_ordinal += 1;
                            }
                            if text_started {
                                self.inner.bus.publish(
                                    event_types::SESSION_TEXT_ENDED,
                                    dir,
                                    json!({
                                        "sessionID": session.id,
                                        "assistantMessageID": assistant_msg_id,
                                        "ordinal": text_ordinal,
                                        "text": text_acc,
                                    }),
                                );
                                if !text_acc.is_empty() {
                                    streamed_blocks.push(AssistantContent::Text {
                                        text: std::mem::take(&mut text_acc),
                                        native: None,
                                        created: Some(text_started_at),
                                        completed: Some(now),
                                    });
                                }
                                text_started = false;
                                text_ordinal += 1;
                            }
                            self.inner.bus.publish(
                                event_types::SESSION_TOOL_INPUT_STARTED,
                                dir,
                                json!({
                                    "sessionID": session.id,
                                    "assistantMessageID": assistant_msg_id,
                                    "id": id,
                                    "name": name,
                                }),
                            );
                            self.inner.bus.publish(
                                event_types::SESSION_TOOL_CALLED,
                                dir,
                                json!({
                                    "sessionID": session.id,
                                    "assistantMessageID": assistant_msg_id,
                                    "id": id,
                                    "name": name,
                                    "input": input,
                                    "executed": true,
                                    "native": native_meta,
                                }),
                            );
                            let new_idx = streamed_blocks.len();
                            native_tool_indices.insert(id.clone(), new_idx);
                            streamed_blocks.push(AssistantContent::Tool {
                                id: id.clone(),
                                name: name.clone(),
                                executed: Some(true),
                                native: Some(native_meta.clone()),
                                state: ToolCallState::Running {
                                    input: input.clone(),
                                    metadata: json!({}),
                                    started: Some(now),
                                },
                                time: Some(ToolTime {
                                    created: now,
                                    ran: Some(now),
                                    completed: None,
                                }),
                            });
                            new_idx
                        };

                        let content_parts = if output.is_empty() {
                            Vec::new()
                        } else {
                            vec![ToolOutputContent::Text { text: output }]
                        };
                        let meta_obj = if metadata.is_object() {
                            metadata
                        } else {
                            json!({})
                        };

                        if let Some(err_msg) = error {
                            let structured = SessionError {
                                error_type: "tool_error".to_owned(),
                                message: err_msg,
                                status: None,
                                response: None,
                                retry_after_ms: None,
                            };
                            self.inner.bus.publish(
                                event_types::SESSION_TOOL_FAILED,
                                dir,
                                json!({
                                    "sessionID": session.id,
                                    "assistantMessageID": assistant_msg_id,
                                    "id": id,
                                    "error": structured,
                                    "metadata": meta_obj,
                                    "content": content_parts,
                                    "executed": true,
                                    "native": native_meta,
                                }),
                            );
                            if let Some(AssistantContent::Tool {
                                name: stored_name,
                                state,
                                time,
                                ..
                            }) = streamed_blocks.get_mut(idx)
                            {
                                *stored_name = name;
                                let started = time.as_ref().and_then(|t| t.ran);
                                *state = ToolCallState::Error {
                                    input,
                                    error: structured,
                                    content: (!content_parts.is_empty()).then_some(content_parts),
                                    metadata: Some(meta_obj),
                                    started,
                                    completed: Some(now),
                                };
                                if let Some(t) = time.as_mut() {
                                    t.completed = Some(now);
                                }
                            }
                        } else {
                            self.inner.bus.publish(
                                event_types::SESSION_TOOL_SUCCESS,
                                dir,
                                json!({
                                    "sessionID": session.id,
                                    "assistantMessageID": assistant_msg_id,
                                    "id": id,
                                    "content": content_parts,
                                    "metadata": meta_obj,
                                    "executed": true,
                                    "native": native_meta,
                                }),
                            );
                            if let Some(AssistantContent::Tool {
                                name: stored_name,
                                state,
                                time,
                                ..
                            }) = streamed_blocks.get_mut(idx)
                            {
                                *stored_name = name;
                                let started = time.as_ref().and_then(|t| t.ran);
                                *state = ToolCallState::Completed {
                                    input,
                                    content: content_parts,
                                    metadata: Some(meta_obj),
                                    started,
                                    completed: Some(now),
                                };
                                if let Some(t) = time.as_mut() {
                                    t.completed = Some(now);
                                }
                            }
                        }
                    }
                    Ok(StreamChunk::Usage(u)) => {
                        usage = u;
                    }
                    Ok(StreamChunk::NativeSessionId(nsid)) => {
                        discovered_native_sid = Some(nsid);
                    }
                    Ok(StreamChunk::Finish { reason }) => {
                        finish_reason = reason;
                    }
                    Err(err) => {
                        step_err = Some(err);
                        break;
                    }
                }
            }

            let stream_res = stream_task
                .await
                .map_err(|e| CoreError::InvalidRequest(format!("provider task panicked: {e}")))?;
            if step_err.is_none()
                && let Err(err) = stream_res
            {
                step_err = Some(err);
            }

            let Some(err) = step_err else {
                break;
            };

            let no_output_emitted = !text_started
                && !reasoning_started
                && streamed_blocks.is_empty()
                && pending_tools.is_empty();
            if err.is_transient() && no_output_emitted && !cancel.is_cancelled() {
                if err.is_timeout_like() {
                    timeout_attempts += 1;
                }
                if attempt < MAX_TRANSIENT_RETRIES && timeout_attempts <= MAX_TIMEOUT_RETRIES {
                    let delay = err.retry_delay(attempt);
                    attempt += 1;
                    let delay_ms = delay.as_millis();
                    let should_surface = attempt > SILENT_RETRY_ATTEMPTS
                        || delay_ms > u128::from(SILENT_RETRY_MAX_DELAY_MS);
                    if should_surface {
                        let at_ms = now_millis()
                            .saturating_add(i64::try_from(delay_ms).unwrap_or(i64::MAX));
                        self.inner.bus.publish(
                            event_types::SESSION_RETRY_SCHEDULED,
                            dir,
                            json!({
                                "sessionID": session.id,
                                "assistantMessageID": assistant_msg_id,
                                "attempt": attempt,
                                "at": at_ms,
                                "error": err.to_session_error(),
                            }),
                        );
                        announced_retry = true;
                    }
                    warn!(
                        session_id = %session.id,
                        attempt,
                        delay_ms,
                        surfaced = should_surface,
                        error = %err,
                        "retrying transient provider transport/HTTP failure"
                    );
                    tokio::select! {
                        () = cancel.cancelled() => {
                            let cancelled_err = pigu_providers::ProviderError::Cancelled;
                            let structured = cancelled_err.to_session_error();
                            finalize_failed_assistant_message(&mut assistant_msg, structured.clone());
                            let _ = self.inner.db.update_message(&session.id, &assistant_msg);
                            self.inner.bus.publish(
                                event_types::SESSION_STEP_FAILED,
                                dir,
                                json!({
                                    "sessionID": session.id,
                                    "assistantMessageID": assistant_msg_id,
                                    "error": structured,
                                }),
                            );
                            return Err(CoreError::Provider(cancelled_err));
                        }
                        () = tokio::time::sleep(delay) => {}
                    }
                    continue;
                }
            }

            if err.is_transient()
                && !no_output_emitted
                && pending_tools.is_empty()
                && !cancel.is_cancelled()
                && allow_mid_stream_continue
            {
                // Preserve already-streamed partial output, close the interrupted step cleanly,
                // and schedule an automatic synthetic continuation step (matching OpenCode's
                // `Outcome.Continue`).
                let interrupted_at = now_millis();
                if reasoning_started {
                    self.inner.bus.publish(
                        event_types::SESSION_REASONING_ENDED,
                        dir,
                        json!({
                            "sessionID": session.id,
                            "assistantMessageID": assistant_msg_id,
                            "ordinal": reasoning_ordinal,
                            "text": reasoning_acc,
                        }),
                    );
                }
                if text_started {
                    self.inner.bus.publish(
                        event_types::SESSION_TEXT_ENDED,
                        dir,
                        json!({
                            "sessionID": session.id,
                            "assistantMessageID": assistant_msg_id,
                            "ordinal": text_ordinal,
                            "text": text_acc,
                        }),
                    );
                }
                let mut partial_blocks = streamed_blocks;
                if !reasoning_acc.is_empty() {
                    partial_blocks.push(AssistantContent::Reasoning {
                        text: reasoning_acc,
                        native: None,
                        time: Some(ReasoningTime {
                            created: reasoning_started_at,
                            completed: Some(interrupted_at),
                        }),
                        created: Some(reasoning_started_at),
                        completed: Some(interrupted_at),
                    });
                }
                if !text_acc.is_empty() {
                    partial_blocks.push(AssistantContent::Text {
                        text: text_acc,
                        native: None,
                        created: Some(text_started_at),
                        completed: Some(interrupted_at),
                    });
                }
                if let SessionMessage::Assistant {
                    content,
                    finish,
                    time,
                    tokens,
                    ..
                } = &mut assistant_msg
                {
                    *content = partial_blocks;
                    *finish = Some("interrupted".to_owned());
                    time.streamed = Some(interrupted_at);
                    time.completed = Some(interrupted_at);
                    *tokens = usage;
                }
                self.inner.db.update_message(&session.id, &assistant_msg)?;
                self.inner.bus.publish(
                    event_types::SESSION_STEP_STREAMED,
                    dir,
                    json!({
                        "sessionID": session.id,
                        "assistantMessageID": assistant_msg_id,
                    }),
                );
                if usage.total() > 0
                    && let Ok((total_cost, total_tokens)) =
                        self.inner.db.record_session_usage(&session.id, 0.0, usage)
                {
                    self.inner.bus.publish(
                        event_types::SESSION_USAGE_UPDATED,
                        dir,
                        json!({
                            "sessionID": session.id,
                            "cost": total_cost,
                            "tokens": total_tokens,
                        }),
                    );
                }
                self.inner.bus.publish(
                    event_types::SESSION_STEP_ENDED,
                    dir,
                    json!({
                        "sessionID": session.id,
                        "assistantMessageID": assistant_msg_id,
                        "finish": "interrupted",
                        "cost": 0.0,
                        "tokens": usage,
                    }),
                );

                let delay = err.retry_delay(0);
                let delay_ms = delay.as_millis();
                if delay_ms > u128::from(SILENT_RETRY_MAX_DELAY_MS) {
                    let at_ms =
                        now_millis().saturating_add(i64::try_from(delay_ms).unwrap_or(i64::MAX));
                    self.inner.bus.publish(
                        event_types::SESSION_RETRY_SCHEDULED,
                        dir,
                        json!({
                            "sessionID": session.id,
                            "assistantMessageID": assistant_msg_id,
                            "attempt": 1,
                            "at": at_ms,
                            "error": err.to_session_error(),
                        }),
                    );
                }
                warn!(
                    session_id = %session.id,
                    delay_ms,
                    error = %err,
                    "mid-stream interruption detected; continuing in next step"
                );
                tokio::select! {
                    () = cancel.cancelled() => {
                        return Err(CoreError::Provider(pigu_providers::ProviderError::Cancelled));
                    }
                    () = tokio::time::sleep(delay) => {}
                }

                let synthetic_msg = SessionMessage::Synthetic {
                    id: generate_ascending_message_id(),
                    session_id: session.id.clone(),
                    text: CONTINUE_AFTER_INCOMPLETE_STREAM.to_owned(),
                    description: Some("Continue after interrupted stream".to_owned()),
                    metadata: None,
                    time: CreatedTime {
                        created: now_millis(),
                    },
                };
                self.inner.db.append_message(&session.id, &synthetic_msg)?;
                self.inner.bus.publish(
                    event_types::SESSION_SYNTHETIC,
                    dir,
                    json!({
                        "sessionID": session.id,
                        "text": CONTINUE_AFTER_INCOMPLETE_STREAM,
                        "description": "Continue after interrupted stream",
                    }),
                );
                return Ok(StepOutcome::ContinueAfterIncompleteStream);
            }

            // Preserve any partial text/reasoning already streamed before surfacing terminal failure.
            if reasoning_started || text_started {
                let failed_at = now_millis();
                if reasoning_started {
                    self.inner.bus.publish(
                        event_types::SESSION_REASONING_ENDED,
                        dir,
                        json!({
                            "sessionID": session.id,
                            "assistantMessageID": assistant_msg_id,
                            "ordinal": 0,
                            "text": reasoning_acc,
                        }),
                    );
                }
                if text_started {
                    self.inner.bus.publish(
                        event_types::SESSION_TEXT_ENDED,
                        dir,
                        json!({
                            "sessionID": session.id,
                            "assistantMessageID": assistant_msg_id,
                            "ordinal": 0,
                            "text": text_acc,
                        }),
                    );
                }
                let mut partial_blocks = Vec::new();
                if !reasoning_acc.is_empty() {
                    partial_blocks.push(AssistantContent::Reasoning {
                        text: reasoning_acc,
                        native: None,
                        time: Some(ReasoningTime {
                            created: step_started,
                            completed: Some(failed_at),
                        }),
                        created: Some(step_started),
                        completed: Some(failed_at),
                    });
                }
                if !text_acc.is_empty() {
                    partial_blocks.push(AssistantContent::Text {
                        text: text_acc,
                        native: None,
                        created: Some(step_started),
                        completed: Some(failed_at),
                    });
                }
                if let SessionMessage::Assistant { content, .. } = &mut assistant_msg {
                    *content = partial_blocks;
                }
            }

            let structured = err.to_session_error();
            finalize_failed_assistant_message(&mut assistant_msg, structured.clone());
            self.finalize_step_snapshot(
                session,
                step_start_snapshot.as_deref(),
                &mut assistant_msg,
            )
            .await;
            let _ = self.inner.db.update_message(&session.id, &assistant_msg);
            self.inner.bus.publish(
                event_types::SESSION_STEP_FAILED,
                dir,
                json!({
                    "sessionID": session.id,
                    "assistantMessageID": assistant_msg_id,
                    "error": structured,
                }),
            );
            return Err(CoreError::Provider(err));
        }

        let streamed_at = now_millis();
        if reasoning_started {
            self.inner.bus.publish(
                event_types::SESSION_REASONING_ENDED,
                dir,
                json!({
                    "sessionID": session.id,
                    "assistantMessageID": assistant_msg_id,
                    "ordinal": reasoning_ordinal,
                    "text": reasoning_acc,
                }),
            );
        }
        if text_started {
            self.inner.bus.publish(
                event_types::SESSION_TEXT_ENDED,
                dir,
                json!({
                    "sessionID": session.id,
                    "assistantMessageID": assistant_msg_id,
                    "ordinal": text_ordinal,
                    "text": text_acc,
                }),
            );
        }

        if let Some(nsid) = discovered_native_sid {
            let mut meta = session.metadata.clone().unwrap_or_else(|| json!({}));
            if let Some(obj) = meta.as_object_mut() {
                obj.insert("nativeSessionID".to_owned(), Value::String(nsid));
                let _ = self.inner.db.update_session(
                    &session.id,
                    &SessionUpdateInput {
                        metadata: Some(meta),
                        ..SessionUpdateInput::default()
                    },
                );
            }
        }

        // Auto-settle any native CLI tool card that never received an explicit finish event before EOF
        // so cards never spin forever after the CLI exits.
        for block in &mut streamed_blocks {
            if let AssistantContent::Tool {
                id,
                state,
                time,
                native,
                ..
            } = block
                && let ToolCallState::Running {
                    input,
                    metadata,
                    started,
                } = state
            {
                let settled_input = std::mem::take(input);
                let settled_meta = std::mem::take(metadata);
                let started_ts = *started;
                self.inner.bus.publish(
                    event_types::SESSION_TOOL_SUCCESS,
                    dir,
                    json!({
                        "sessionID": session.id,
                        "assistantMessageID": assistant_msg_id,
                        "id": id,
                        "content": [],
                        "metadata": settled_meta,
                        "executed": true,
                        "native": native,
                    }),
                );
                *state = ToolCallState::Completed {
                    input: settled_input,
                    content: Vec::new(),
                    metadata: Some(settled_meta),
                    started: started_ts,
                    completed: Some(streamed_at),
                };
                if let Some(t) = time.as_mut() {
                    t.completed = Some(streamed_at);
                }
            }
        }

        // Build content parts in chronological order prior to engine-owned tool execution.
        let mut content_blocks = streamed_blocks;
        if !reasoning_acc.is_empty() {
            content_blocks.push(AssistantContent::Reasoning {
                text: reasoning_acc,
                native: None,
                time: Some(ReasoningTime {
                    created: reasoning_started_at,
                    completed: Some(streamed_at),
                }),
                created: Some(reasoning_started_at),
                completed: Some(streamed_at),
            });
        }
        if !text_acc.is_empty() {
            content_blocks.push(AssistantContent::Text {
                text: text_acc,
                native: None,
                created: Some(text_started_at),
                completed: Some(streamed_at),
            });
        }
        let tool_start_idx = content_blocks.len();
        for (cid, cname, cargs) in &pending_tools {
            content_blocks.push(AssistantContent::Tool {
                id: cid.clone(),
                name: cname.clone(),
                executed: Some(true),
                native: None,
                state: ToolCallState::Running {
                    input: cargs.clone(),
                    metadata: json!({}),
                    started: None,
                },
                time: Some(ToolTime {
                    created: streamed_at,
                    ran: Some(streamed_at),
                    completed: None,
                }),
            });
        }

        if let SessionMessage::Assistant {
            content,
            time,
            tokens,
            ..
        } = &mut assistant_msg
        {
            *content = content_blocks;
            time.streamed = Some(streamed_at);
            *tokens = usage;
        }
        self.inner.db.update_message(&session.id, &assistant_msg)?;
        self.inner.bus.publish(
            event_types::SESSION_STEP_STREAMED,
            dir,
            json!({
                "sessionID": session.id,
                "assistantMessageID": assistant_msg_id,
            }),
        );

        // Execute each requested tool and settle its state durably.
        let had_tools = !pending_tools.is_empty();
        for (offset, (cid, cname, cargs)) in pending_tools.into_iter().enumerate() {
            let tool_started = now_millis();
            self.inner.bus.publish(
                event_types::SESSION_TOOL_CALLED,
                dir,
                json!({
                    "sessionID": session.id,
                    "assistantMessageID": assistant_msg_id,
                    "id": cid,
                    "name": cname,
                    "input": cargs,
                    "executed": true,
                }),
            );

            let exec_res = self
                .inner
                .tools
                .execute(&cname, cargs.clone(), &tool_ctx)
                .await;
            let tool_done = now_millis();

            let settled_state = match exec_res {
                Ok(out) => {
                    self.inner.bus.publish(
                        event_types::SESSION_TOOL_SUCCESS,
                        dir,
                        json!({
                            "sessionID": session.id,
                            "assistantMessageID": assistant_msg_id,
                            "id": cid,
                            "content": out.content,
                            "metadata": out.metadata,
                            "executed": true,
                        }),
                    );
                    ToolCallState::Completed {
                        input: cargs,
                        content: out.content,
                        metadata: out.metadata,
                        started: None,
                        completed: None,
                    }
                }
                Err(err) => {
                    let structured = err.to_session_error();
                    self.inner.bus.publish(
                        event_types::SESSION_TOOL_FAILED,
                        dir,
                        json!({
                            "sessionID": session.id,
                            "assistantMessageID": assistant_msg_id,
                            "id": cid,
                            "error": structured,
                            "executed": true,
                        }),
                    );
                    ToolCallState::Error {
                        input: cargs,
                        error: structured,
                        content: None,
                        metadata: None,
                        started: None,
                        completed: None,
                    }
                }
            };

            if let SessionMessage::Assistant { content, .. } = &mut assistant_msg
                && let Some(AssistantContent::Tool { state, time, .. }) =
                    content.get_mut(tool_start_idx + offset)
            {
                *state = settled_state;
                *time = Some(ToolTime {
                    created: tool_started,
                    ran: Some(tool_started),
                    completed: Some(tool_done),
                });
            }
            self.inner.db.update_message(&session.id, &assistant_msg)?;
        }

        let completed_at = now_millis();
        self.finalize_step_snapshot(session, step_start_snapshot.as_deref(), &mut assistant_msg)
            .await;
        if let SessionMessage::Assistant { finish, time, .. } = &mut assistant_msg {
            *finish = Some(if had_tools {
                "tool-calls".to_owned()
            } else {
                finish_reason.clone()
            });
            time.completed = Some(completed_at);
        }
        self.inner.db.update_message(&session.id, &assistant_msg)?;

        if let Ok((total_cost, total_tokens)) =
            self.inner.db.record_session_usage(&session.id, 0.0, usage)
        {
            self.inner.bus.publish(
                event_types::SESSION_USAGE_UPDATED,
                dir,
                json!({
                    "sessionID": session.id,
                    "cost": total_cost,
                    "tokens": total_tokens,
                }),
            );
        }

        self.inner.bus.publish(
            event_types::SESSION_STEP_ENDED,
            dir,
            json!({
                "sessionID": session.id,
                "assistantMessageID": assistant_msg_id,
                "finish": if had_tools { "tool-calls" } else { finish_reason.as_str() },
                "cost": 0.0,
                "tokens": usage,
            }),
        );

        if had_tools {
            Ok(StepOutcome::ContinueWithToolResults)
        } else {
            Ok(StepOutcome::Done)
        }
    }

    async fn run_compaction(
        &self,
        session: &SessionInfo,
        input_id: Option<&str>,
        reason: &str,
        cancel: CancellationToken,
    ) -> CoreResult<()> {
        let dir = Some(session.location.directory.as_str());
        let msg_id = input_id
            .filter(|s| !s.is_empty())
            .map_or_else(generate_ascending_message_id, ToOwned::to_owned);
        self.inner.bus.publish(
            event_types::SESSION_COMPACTION_STARTED,
            dir,
            json!({
                "sessionID": session.id,
                "inputID": msg_id,
                "reason": reason,
            }),
        );

        let context = self.inner.db.load_session_context(&session.id)?;
        let model = self.resolve_effective_model(session).ok_or_else(|| {
            CoreError::NoModelConfigured("no model available for context compaction".to_owned())
        })?;

        // Delegate to vendor-native compaction first for supported native CLI engines
        // (Antigravity `/compact`, Claude Code `/compact`, Codex `thread/compact/start`).
        let native_session_id = resolve_native_session_id(session);

        if let Some(ref native_sid) = native_session_id
            && let Some((native_engine, binary_path)) =
                self.inner.providers.resolve_native_engine(&model)
            && supports_native_slash_command(
                native_engine,
                "compact",
                &self.inner.config.home_dir,
                Some(std::path::Path::new(&session.location.directory)),
            )
        {
            match run_native_compact(
                native_engine,
                &binary_path,
                std::path::Path::new(&session.location.directory),
                &self.inner.config.home_dir,
                native_sid,
                &model.id,
                cancel.clone(),
            )
            .await
            {
                Ok(Some(native_res)) => {
                    let native_meta = json!({
                        "engine": native_engine.as_str(),
                        "sessionID": native_sid,
                    });
                    let usage = native_res.tokens.unwrap_or_default();
                    let compaction_msg = SessionMessage::Compaction {
                        id: msg_id.clone(),
                        session_id: session.id.clone(),
                        status: "completed".to_owned(),
                        reason: reason.to_owned(),
                        summary: native_res.summary.clone(),
                        model: Some(model.clone()),
                        native: Some(native_meta.clone()),
                        error: None,
                        cost: None,
                        tokens: native_res.tokens,
                        metadata: None,
                        time: CreatedTime {
                            created: now_millis(),
                        },
                    };
                    self.inner.db.append_message(&session.id, &compaction_msg)?;
                    if usage.total() > 0 {
                        let _ = self.inner.db.record_session_usage(&session.id, 0.0, usage);
                    }
                    self.inner.bus.publish(
                        event_types::SESSION_COMPACTION_ENDED,
                        dir,
                        json!({
                            "sessionID": session.id,
                            "inputID": msg_id,
                            "reason": reason,
                            "model": model,
                            "native": native_meta,
                            "text": native_res.summary,
                            "tokens": native_res.tokens,
                        }),
                    );
                    return Ok(());
                }
                Ok(None) => {
                    debug!(
                        session_id = %session.id,
                        engine = native_engine.as_str(),
                        "native CLI compaction unavailable or returned no checkpoint; falling back to LLM summary"
                    );
                }
                Err(err) => {
                    let structured = err.to_session_error();
                    self.inner.bus.publish(
                        event_types::SESSION_COMPACTION_FAILED,
                        dir,
                        json!({
                            "sessionID": session.id,
                            "inputID": msg_id,
                            "reason": reason,
                            "error": structured,
                        }),
                    );
                    return Err(CoreError::Provider(err));
                }
            }
        }

        let provider = self.inner.providers.resolve_provider(&model)?;

        let workspace_dir = PathBuf::from(&session.location.directory);
        let skill_cfg = self.inner.skill_config.clone();
        let mut messages = tokio::task::spawn_blocking(move || {
            build_chat_history(&context, &workspace_dir, &skill_cfg)
        })
        .await
        .unwrap_or_default();
        messages.push(ChatMessage::User(vec![UserContentPart::Text(
            "Produce a concise, high-signal technical summary of our conversation so far (goals, completed changes, key file paths, open tasks, and constraints) so future steps can continue seamlessly."
                .to_owned(),
        )]));

        let chat_req = ChatRequest {
            model: model.clone(),
            system: vec![
                "You are compacting a Pigu coding session into a faithful handoff summary."
                    .to_owned(),
            ],
            messages,
            tools: Vec::new(),
            max_tokens: Some(2_048),
            temperature: Some(0.2),
            cwd: PathBuf::from(&session.location.directory),
            session_id: session.id.clone(),
            native_session_id: None,
            mcp_bridge: None,
            native_context: None,
        };

        let (tx, mut rx) = mpsc::channel(64);
        let stream_task = tokio::spawn(async move { provider.stream(chat_req, tx, cancel).await });

        let mut summary = String::new();
        let mut usage = TokenUsage::default();
        while let Some(item) = rx.recv().await {
            match item {
                Ok(StreamChunk::TextDelta(delta)) => {
                    summary.push_str(&delta);
                    self.inner.bus.publish(
                        event_types::SESSION_COMPACTION_DELTA,
                        dir,
                        json!({ "sessionID": session.id, "text": delta }),
                    );
                }
                Ok(StreamChunk::Usage(u)) => usage = u,
                Ok(_) => {}
                Err(err) => {
                    let structured = err.to_session_error();
                    self.inner.bus.publish(
                        event_types::SESSION_COMPACTION_FAILED,
                        dir,
                        json!({
                            "sessionID": session.id,
                            "inputID": msg_id,
                            "reason": reason,
                            "error": structured,
                        }),
                    );
                    return Err(CoreError::Provider(err));
                }
            }
        }
        let stream_res = stream_task
            .await
            .map_err(|e| CoreError::InvalidRequest(format!("compaction task failed: {e}")))?;
        if let Err(err) = stream_res {
            let structured = err.to_session_error();
            self.inner.bus.publish(
                event_types::SESSION_COMPACTION_FAILED,
                dir,
                json!({
                    "sessionID": session.id,
                    "inputID": msg_id,
                    "reason": reason,
                    "error": structured,
                }),
            );
            return Err(CoreError::Provider(err));
        }

        let compaction_msg = SessionMessage::Compaction {
            id: msg_id.clone(),
            session_id: session.id.clone(),
            status: "completed".to_owned(),
            reason: reason.to_owned(),
            summary: summary.clone(),
            model: Some(model.clone()),
            native: None,
            error: None,
            cost: None,
            tokens: Some(usage),
            metadata: None,
            time: CreatedTime {
                created: now_millis(),
            },
        };
        self.inner.db.append_message(&session.id, &compaction_msg)?;
        let _ = self.inner.db.record_session_usage(&session.id, 0.0, usage);

        self.inner.bus.publish(
            event_types::SESSION_COMPACTION_ENDED,
            dir,
            json!({
                "sessionID": session.id,
                "inputID": msg_id,
                "reason": reason,
                "model": model,
                "text": summary,
                "tokens": usage,
            }),
        );
        Ok(())
    }

    async fn build_system_prompts(
        &self,
        session: &SessionInfo,
        agent: &pigu_schema::provider::AgentInfo,
    ) -> (Vec<String>, NativeCliContext) {
        let mut blocks = Vec::new();
        if let Some(prompt) = &agent.prompt {
            blocks.push(prompt.clone());
        }
        blocks.push(format!(
            "Workspace directory: {}",
            session.location.directory
        ));

        let collab_instructions = build_collaboration_instructions(
            resolve_collaboration_mode(session),
            &session.location.directory,
        );
        if !collab_instructions.is_empty() {
            blocks.push(collab_instructions);
        }

        // Inject enabled long-term Visual Memories (shared with both cloud models and native CLIs).
        let mut memories_block = None;
        let store = self.inner.memory.clone();
        let dir_for_mem = session.location.directory.clone();
        if let Ok(Ok(snap)) = tokio::task::spawn_blocking(move || {
            store.snapshot(&dir_for_mem, &MemorySnapshotInput::default())
        })
        .await
        {
            let active_memories: Vec<String> = snap
                .items
                .iter()
                .filter(|item| item.enabled)
                .take(20)
                .map(|item| format!("- **{}**: {}", item.title, item.content.trim()))
                .collect();
            if !active_memories.is_empty() {
                let formatted =
                    format!("# Pigu Persistent Memories\n{}", active_memories.join("\n"));
                blocks.push(formatted.clone());
                memories_block = Some(formatted);
            }
        }

        // Layer 1 VS Code IDE context injection (ONLY for top-level user-facing sessions).
        let mut ide_context_block = None;
        if is_top_level_session(session) {
            let bridge_cfg = default_bridge_config_path(&self.inner.config.home_dir);
            if let Some(state_resp) = fetch_vscode_state(
                self.inner.providers.http_client(),
                &bridge_cfg,
                &session.location.directory,
            )
            .await
                && state_resp.active
                && let Some(state) = state_resp.state
            {
                let formatted = format_vscode_context(&state, &session.location.directory);
                blocks.push(formatted.clone());
                ide_context_block = Some(formatted);
            }
        }

        let native_context = NativeCliContext {
            plan_mode: agent.id.eq_ignore_ascii_case("plan"),
            memories: memories_block,
            ide_context: ide_context_block,
        };

        (blocks, native_context)
    }

    async fn finalize_step_snapshot(
        &self,
        session: &SessionInfo,
        start_tree: Option<&str>,
        assistant_msg: &mut SessionMessage,
    ) {
        let Some(start) = start_tree.map(ToOwned::to_owned) else {
            return;
        };
        let snapshots = self.inner.snapshots.clone();
        let project_id = session.project_id.clone();
        let cwd = PathBuf::from(&session.location.directory);
        let start_for_task = start.clone();
        let computed = tokio::task::spawn_blocking(move || {
            let end = match snapshots.capture(&project_id, &cwd) {
                Ok(snap) => snap,
                Err(err) => {
                    warn!(error = %err, "failed to capture post-step workspace snapshot");
                    None
                }
            };
            let files = if let Some(ref end_tree) = end {
                snapshots
                    .changed_files(&project_id, &cwd, &start_for_task, end_tree)
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            StepSnapshot {
                start: Some(start_for_task),
                end,
                files: (!files.is_empty()).then_some(files),
            }
        })
        .await;
        if let Ok(step_snapshot) = computed
            && let SessionMessage::Assistant { snapshot, .. } = assistant_msg
        {
            *snapshot = serde_json::to_value(step_snapshot).ok();
        }
    }

    fn build_tool_context(&self, session: &SessionInfo, cancel: CancellationToken) -> ToolContext {
        ToolContext {
            session_id: session.id.clone(),
            project_id: session.project_id.clone(),
            cwd: PathBuf::from(&session.location.directory),
            is_top_level_session: is_top_level_session(session),
            home_dir: self.inner.config.home_dir.clone(),
            memory: self.inner.memory.clone(),
            skill_config: self.inner.skill_config.clone(),
            todos: self.inner.todos.clone(),
            http_client: self.inner.providers.http_client().clone(),
            permission_checker: Some(Arc::new(self.inner.permissions.clone())),
            form_prompter: Some(Arc::new(self.inner.forms.clone())),
            cancel,
        }
    }
}

fn resolve_native_session_id(session: &SessionInfo) -> Option<String> {
    let meta = session.metadata.as_ref()?;
    if let Some(nsid) = meta
        .get("nativeSessionID")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(nsid.to_owned());
    }
    if meta.get("nativeSessionDetached").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    meta.get("externalID")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

enum StepOutcome {
    ContinueWithToolResults,
    ContinueAfterIncompleteStream,
    Done,
}

fn is_top_level_session(session: &SessionInfo) -> bool {
    if session.parent_id.is_some() {
        return false;
    }
    if let Some(meta) = &session.metadata {
        if meta.get("piguRemoteSubagent").and_then(Value::as_bool) == Some(true)
            || meta.get("piguRemoteTeamWorker").and_then(Value::as_bool) == Some(true)
            || meta.get("swarmRole").and_then(Value::as_str) == Some("worker")
        {
            return false;
        }
    }
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CollaborationMode {
    Single,
    Subagent,
    Swarm,
    Open,
}

impl CollaborationMode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Subagent | Self::Open => "subagent",
            Self::Swarm => "swarm",
        }
    }

    const fn tool_flags(self) -> (bool, bool) {
        match self {
            Self::Single => (false, false),
            Self::Subagent => (true, false),
            Self::Swarm => (false, true),
            Self::Open => (true, true),
        }
    }
}

fn session_denies_subagent(session: &SessionInfo) -> bool {
    session.permissions.as_ref().is_some_and(|rules| {
        rules
            .iter()
            .any(|r| r.action == "subagent" && r.decision == PermissionDecision::Deny)
    })
}

fn resolve_collaboration_mode(session: &SessionInfo) -> CollaborationMode {
    if let Some(meta) = &session.metadata {
        // Remote SSH workers / subagents execute on another host without access to the
        // coordinator's local Swarm board; keep them in Single mode so they do not see
        // phantom remote `swarm_*` tools or conflicting `<collaboration_mode>` prompts.
        if meta.get("piguRemoteTeamWorker").and_then(Value::as_bool) == Some(true)
            || meta.get("piguRemoteSubagent").and_then(Value::as_bool) == Some(true)
        {
            return CollaborationMode::Single;
        }
        if meta.get(SWARM_ROOT_SESSION_METADATA_KEY).is_some()
            || meta.get(SWARM_MEMBER_METADATA_KEY).is_some()
            || meta.get(SWARM_ROLE_METADATA_KEY).is_some()
        {
            return CollaborationMode::Swarm;
        }
        if let Some(mode) = meta.get("piguCollaborationMode").and_then(Value::as_str) {
            match mode {
                "swarm" | "team" => return CollaborationMode::Swarm,
                "subagent" => return CollaborationMode::Subagent,
                "single" => return CollaborationMode::Single,
                _ => {}
            }
        }
    }
    if session_denies_subagent(session) {
        CollaborationMode::Single
    } else if is_top_level_session(session) {
        CollaborationMode::Open
    } else {
        CollaborationMode::Single
    }
}

fn is_native_cli_model(model: &ModelRef) -> bool {
    model.provider_id == "local"
        || model.provider_id == "native-cli"
        || model.provider_id.starts_with("local:")
        || model.provider_id.starts_with("local/")
        || ExternalSourceApp::from_slug(&model.provider_id).is_some()
}

fn build_collaboration_instructions(mode: CollaborationMode, workspace_dir: &str) -> String {
    match mode {
        CollaborationMode::Single => String::new(),
        CollaborationMode::Subagent => format!(
            "Pigu SubAgent Mode is active for workspace `{workspace_dir}`.\n\
             - Use the Pigu MCP `subagent` tool to delegate focused or parallel tasks to specialized SubAgents (built-in `explore`, `general`, custom roles, or ad-hoc roles with optional `system`, `model`, `server`, `background`).\n\
             - Use `subagent_create` when the user asks in natural language to create or persist a new reusable SubAgent role (with `id`, `description`, `system`, optional `model`, `readOnly`, `scope`, `server`).\n\
             - Use `subagent_list` to inspect configured SubAgent roles, models, connected SSH servers, and active runs.\n\
             - Prefer Pigu's `subagent` MCP tools over any CLI-private subagent mechanism so child sessions, models, and remote SSH targets appear live in Pigu."
        ),
        CollaborationMode::Swarm => format!(
            "Pigu Team (Swarm) Mode is active for workspace `{workspace_dir}`.\n\
             - Use the Pigu MCP `swarm_manage` tool (`action`: `status`, `add`, `model`, `kill`, `merge`, `title`) to spawn parallel Team workers (with `workspace: \"worktree\"` or remote SSH `server`), set the Team title, or merge finished worktrees.\n\
             - Use `swarm_post` to coordinate on the shared Team message board (include `@leader`, `@<worker>`, or `@all` to wake teammates).\n\
             - Use `swarm_task` (`list`, `create`, `claim`, `update`, `complete`) to manage the shared Team task board.\n\
             - Always use Pigu's `swarm_*` MCP tools so all teammates, tasks, worktrees, and messages synchronize live in Pigu's Team panel."
        ),
        CollaborationMode::Open => format!(
            "Pigu Multi-Agent MCP tools are available for workspace `{workspace_dir}` when requested by the user:\n\
             - For SubAgent delegation or creating custom SubAgents via natural language, use Pigu's `subagent`, `subagent_create`, and `subagent_list` tools.\n\
             - For multi-agent Team collaboration with shared board/tasks/worktrees, use Pigu's `swarm_manage`, `swarm_post`, and `swarm_task` tools."
        ),
    }
}

fn inbox_item_to_message(item: &SessionInboxItem) -> Option<SessionMessage> {
    match item.item_type.as_str() {
        "user" => {
            let text = item
                .payload
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let files: Vec<PromptFileAttachment> = item
                .payload
                .get("files")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            let agents: Option<Vec<Value>> = item
                .payload
                .get("agents")
                .and_then(Value::as_array)
                .filter(|arr| !arr.is_empty())
                .cloned();
            let skills: Option<Vec<Value>> = item
                .payload
                .get("skills")
                .and_then(Value::as_array)
                .filter(|arr| !arr.is_empty())
                .cloned();
            let metadata = item
                .payload
                .get("metadata")
                .filter(|v| !v.is_null())
                .cloned();
            Some(SessionMessage::User {
                id: item.id.clone(),
                session_id: item.session_id.clone(),
                text,
                files,
                agents,
                skills,
                metadata,
                time: item.time,
            })
        }
        "synthetic" => {
            let text = item
                .payload
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let description = item
                .payload
                .get("description")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let metadata = item
                .payload
                .get("metadata")
                .filter(|v| !v.is_null())
                .cloned();
            Some(SessionMessage::Synthetic {
                id: item.id.clone(),
                session_id: item.session_id.clone(),
                text,
                description,
                metadata,
                time: item.time,
            })
        }
        _ => None,
    }
}

fn percent_decode_path(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'%'
            && idx + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[idx + 1] as char).to_digit(16),
                (bytes[idx + 2] as char).to_digit(16),
            )
        {
            out.push(u8::try_from((hi << 4) | lo).unwrap_or(b'?'));
            idx += 3;
            continue;
        }
        out.push(bytes[idx]);
        idx += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_file_uri_and_lines(raw_uri: &str) -> Option<(PathBuf, Option<(usize, usize)>)> {
    let trimmed = raw_uri.trim();
    if trimmed.is_empty() || trimmed.starts_with("data:") || trimmed.starts_with("media:") {
        return None;
    }
    let (base, query) = trimmed
        .split_once('?')
        .map_or((trimmed, None), |(b, q)| (b, Some(q)));
    let raw_path = base
        .strip_prefix("file://localhost")
        .or_else(|| base.strip_prefix("file://"))
        .unwrap_or(base);
    let decoded = percent_decode_path(raw_path);
    if decoded.is_empty() {
        return None;
    }

    let mut start_line: Option<usize> = None;
    let mut end_line: Option<usize> = None;
    if let Some(q) = query {
        for pair in q.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k == "start" {
                    start_line = v.parse::<usize>().ok().filter(|n| *n > 0);
                } else if k == "end" {
                    end_line = v.parse::<usize>().ok().filter(|n| *n > 0);
                }
            }
        }
    }
    let lines = start_line.map(|s| {
        let e = end_line.unwrap_or(s).max(s);
        (s, e)
    });
    Some((PathBuf::from(decoded), lines))
}

fn format_attached_file_part(file: &PromptFileAttachment, workspace_dir: &Path) -> String {
    const MAX_INLINE_LINES: usize = 200;
    const MAX_INLINE_BYTES: usize = 16_384;

    let candidate_uri = if file.uri.trim().is_empty() {
        file.source
            .as_ref()
            .and_then(|s| s.get("uri"))
            .and_then(Value::as_str)
            .unwrap_or_default()
    } else {
        file.uri.as_str()
    };

    if let Some((path, lines)) = parse_file_uri_and_lines(candidate_uri) {
        let display_path = path
            .strip_prefix(workspace_dir)
            .ok()
            .map(|rel| rel.to_string_lossy().replace('\\', "/"))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        if let Some((start, end)) = lines {
            let abs_path = if path.is_absolute() {
                path.clone()
            } else {
                workspace_dir.join(&path)
            };
            if let Ok(content) = std::fs::read_to_string(&abs_path) {
                use std::fmt::Write;
                let mut snippet = String::new();
                for (zero_idx, line) in content.lines().enumerate() {
                    let line_no = zero_idx + 1;
                    if line_no < start {
                        continue;
                    }
                    if line_no > end || (line_no - start) >= MAX_INLINE_LINES {
                        break;
                    }
                    if snippet.len() + line.len() + 16 > MAX_INLINE_BYTES {
                        snippet.push_str("... [truncated]\n");
                        break;
                    }
                    let _ = writeln!(&mut snippet, "{line_no}: {line}");
                }
                if !snippet.is_empty() {
                    return format!(
                        "<attached_file path=\"{display_path}\" lines=\"{start}-{end}\">\n{}</attached_file>",
                        snippet.trim_end()
                    );
                }
            }
            return format!("[Attached file: {display_path}#L{start}-L{end}]");
        }
        return match file
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(desc) => format!("[Attached file: {display_path} — {desc}]"),
            None => format!("[Attached file: {display_path}]"),
        };
    }

    let label = file
        .name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(candidate_uri);
    format!("[Attached file: {label}]")
}

fn build_chat_history(
    messages: &[SessionMessage],
    workspace_dir: &Path,
    skill_config: &SkillDiscoveryConfig,
) -> Vec<ChatMessage> {
    let mut cached_skills = None;
    let mut out = Vec::new();
    for msg in messages {
        match msg {
            SessionMessage::User {
                text,
                files,
                skills,
                ..
            } => {
                let mut parts = Vec::new();
                if let Some(skill_vals) = skills {
                    for skill_val in skill_vals {
                        let id = skill_val
                            .get("id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or_default();
                        let name = skill_val
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(id);
                        if id.is_empty() && name.is_empty() {
                            continue;
                        }
                        if let Some(inline_text) = skill_val
                            .get("text")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            parts.push(UserContentPart::Text(format!(
                                "<skill name=\"{name}\">\n{inline_text}\n</skill>"
                            )));
                            continue;
                        }
                        let catalog = cached_skills.get_or_insert_with(|| {
                            discover_skills(workspace_dir, skill_config).unwrap_or_default()
                        });
                        if let Some(found) = catalog.iter().find(|s| {
                            s.id.eq_ignore_ascii_case(id) || s.name.eq_ignore_ascii_case(name)
                        }) {
                            parts.push(UserContentPart::Text(format!(
                                "<skill name=\"{}\" path=\"{}\">\n{}\n</skill>",
                                found.id,
                                found.path,
                                found.content.trim()
                            )));
                        } else {
                            parts.push(UserContentPart::Text(format!("[Attached skill: {name}]")));
                        }
                    }
                }
                if !text.is_empty() {
                    parts.push(UserContentPart::Text(text.clone()));
                }
                for file in files {
                    if let (Some(mime), Some(data)) = (file.mime.as_deref(), file.data.as_deref())
                        && mime.starts_with("image/")
                    {
                        parts.push(UserContentPart::ImageBase64 {
                            mime: mime.to_owned(),
                            data: data.to_owned(),
                        });
                    } else if let Some((mime, data)) = parse_image_data_uri(&file.uri) {
                        parts.push(UserContentPart::ImageBase64 { mime, data });
                    } else {
                        parts.push(UserContentPart::Text(format_attached_file_part(
                            file,
                            workspace_dir,
                        )));
                    }
                }
                if !parts.is_empty() {
                    out.push(ChatMessage::User(parts));
                }
            }
            SessionMessage::Skill { skill, text, .. } => {
                if !text.trim().is_empty() {
                    out.push(ChatMessage::User(vec![UserContentPart::Text(format!(
                        "<skill name=\"{skill}\">\n{}\n</skill>",
                        text.trim()
                    ))]));
                }
            }
            SessionMessage::Synthetic { text, .. } => {
                out.push(ChatMessage::User(vec![UserContentPart::Text(text.clone())]));
            }
            SessionMessage::Compaction {
                status, summary, ..
            } if status == "completed" => {
                out.push(ChatMessage::User(vec![UserContentPart::Text(format!(
                    "# Compacted Session Summary\n{summary}"
                ))]));
            }
            SessionMessage::Shell {
                command, output, ..
            } => {
                let text = SessionMessage::shell_output_text(output);
                out.push(ChatMessage::User(vec![UserContentPart::Text(format!(
                    "User executed shell command `{command}`:\n{text}"
                ))]));
            }
            SessionMessage::Assistant { content, .. } => {
                let mut assistant_blocks = Vec::new();
                let mut tool_results = Vec::new();
                for block in content {
                    match block {
                        AssistantContent::Text { text, .. } if !text.is_empty() => {
                            assistant_blocks.push(AssistantMessageBlock::Text(text.clone()));
                        }
                        AssistantContent::Reasoning { text, .. } if !text.is_empty() => {
                            assistant_blocks.push(AssistantMessageBlock::Reasoning(text.clone()));
                        }
                        AssistantContent::Tool {
                            id, name, state, ..
                        } => match state {
                            ToolCallState::Completed { input, content, .. } => {
                                assistant_blocks.push(AssistantMessageBlock::ToolCall {
                                    id: id.clone(),
                                    name: name.clone(),
                                    arguments: input.clone(),
                                });
                                let joined = content
                                    .iter()
                                    .filter_map(|c| match c {
                                        ToolOutputContent::Text { text } => Some(text.as_str()),
                                        ToolOutputContent::File { .. }
                                        | ToolOutputContent::Image { .. } => None,
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                tool_results.push(ChatMessage::ToolResult {
                                    tool_call_id: id.clone(),
                                    name: name.clone(),
                                    content: joined,
                                    is_error: false,
                                });
                            }
                            ToolCallState::Error { input, error, .. } => {
                                assistant_blocks.push(AssistantMessageBlock::ToolCall {
                                    id: id.clone(),
                                    name: name.clone(),
                                    arguments: input.clone(),
                                });
                                tool_results.push(ChatMessage::ToolResult {
                                    tool_call_id: id.clone(),
                                    name: name.clone(),
                                    content: format!("Error: {}", error.message),
                                    is_error: true,
                                });
                            }
                            ToolCallState::Streaming { .. } | ToolCallState::Running { .. } => {}
                        },
                        _ => {}
                    }
                }
                if !assistant_blocks.is_empty() {
                    out.push(ChatMessage::Assistant(assistant_blocks));
                }
                out.extend(tool_results);
            }
            _ => {}
        }
    }
    out
}

fn finalize_failed_assistant_message(msg: &mut SessionMessage, err: SessionError) {
    if let SessionMessage::Assistant {
        finish,
        error,
        time,
        ..
    } = msg
    {
        *finish = Some("error".to_owned());
        *error = Some(err);
        time.completed = Some(now_millis());
    }
}

fn core_error_to_session_error(err: &CoreError) -> SessionError {
    match err {
        CoreError::Provider(p) => p.to_session_error(),
        CoreError::Tool(t) => t.to_session_error(),
        _ => SessionError {
            error_type: "session_error".to_owned(),
            message: err.to_string(),
            status: None,
            response: None,
            retry_after_ms: None,
        },
    }
}

fn map_db_err(err: DbError) -> CoreError {
    match err {
        DbError::SessionNotFound(id) => CoreError::SessionNotFound(id),
        DbError::MessageNotFound(id) => CoreError::MessageNotFound(id),
        DbError::InboxConflict { id, reason } => CoreError::Conflict {
            resource: id,
            message: reason,
        },
        DbError::PermissionNotFound(id) => CoreError::PermissionSavedNotFound(id),
        DbError::PermissionConflict { action, resource } => CoreError::Conflict {
            resource: format!("{action}:{resource}"),
            message: format!("permission rule already exists for {action} on {resource}"),
        },
        other => CoreError::Db(other),
    }
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use async_trait::async_trait;
    use pigu_db::OpenOptions;
    use pigu_providers::{LlmProvider, ProviderResult};
    use pigu_schema::permission::PermissionReplyDecision;
    use pigu_schema::provider::{
        ModelCapabilities, ModelCost, ModelInfo, ModelLimit, ProviderInfo, ProviderProtocol,
    };
    use pigu_schema::session::TokenCacheUsage;
    use tempfile::TempDir;

    use super::*;

    struct ScriptedMockProvider {
        step: AtomicUsize,
        mode: &'static str,
    }

    #[async_trait]
    impl LlmProvider for ScriptedMockProvider {
        async fn stream(
            &self,
            _request: ChatRequest,
            tx: mpsc::Sender<ProviderResult<StreamChunk>>,
            _cancel: CancellationToken,
        ) -> ProviderResult<()> {
            let idx = self.step.fetch_add(1, Ordering::SeqCst);
            match (self.mode, idx) {
                ("tool-flow", 0) => {
                    let _ = tx
                        .send(Ok(StreamChunk::ReasoningDelta("Need to write file".into())))
                        .await;
                    let _ = tx
                        .send(Ok(StreamChunk::ToolCall {
                            id: "call_w1".into(),
                            name: "write".into(),
                            arguments: json!({ "path": "note.txt", "content": "pure rust" }),
                        }))
                        .await;
                    let _ = tx
                        .send(Ok(StreamChunk::Usage(TokenUsage {
                            input: 12,
                            output: 8,
                            reasoning: 4,
                            cache: TokenCacheUsage::default(),
                        })))
                        .await;
                    let _ = tx
                        .send(Ok(StreamChunk::Finish {
                            reason: "tool-calls".into(),
                        }))
                        .await;
                }
                ("tool-flow", 1) => {
                    let _ = tx
                        .send(Ok(StreamChunk::TextDelta(
                            "All done: wrote note.txt.".into(),
                        )))
                        .await;
                    let _ = tx
                        .send(Ok(StreamChunk::Usage(TokenUsage {
                            input: 20,
                            output: 10,
                            reasoning: 0,
                            cache: TokenCacheUsage::default(),
                        })))
                        .await;
                    let _ = tx
                        .send(Ok(StreamChunk::Finish {
                            reason: "stop".into(),
                        }))
                        .await;
                }
                ("shell-permission", 0) => {
                    let _ = tx
                        .send(Ok(StreamChunk::ToolCall {
                            id: "call_sh1".into(),
                            name: "shell".into(),
                            arguments: json!({ "command": "echo permission-granted" }),
                        }))
                        .await;
                    let _ = tx
                        .send(Ok(StreamChunk::Finish {
                            reason: "tool-calls".into(),
                        }))
                        .await;
                }
                _ => {
                    let _ = tx
                        .send(Ok(StreamChunk::TextDelta(
                            "Summary or final answer.".into(),
                        )))
                        .await;
                    let _ = tx
                        .send(Ok(StreamChunk::Finish {
                            reason: "stop".into(),
                        }))
                        .await;
                }
            }
            Ok(())
        }
    }

    fn make_engine(dir: &TempDir, mode: &'static str, auto_approve: bool) -> SessionEngine {
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();
        let providers = ProviderRegistry::empty();
        let mut models = BTreeMap::new();
        models.insert(
            "mock-1".into(),
            ModelInfo {
                id: "mock-1".into(),
                provider_id: "mock".into(),
                name: "Mock Model".into(),
                protocol: Some(ProviderProtocol::OpenAiChat),
                model_type: "chat".into(),
                limit: ModelLimit::default(),
                cost: ModelCost::default(),
                capabilities: ModelCapabilities::default(),
                variants: Vec::new(),
                status: "active".into(),
            },
        );
        providers.register_override(
            ProviderInfo {
                id: "mock".into(),
                name: "Mock".into(),
                source: "custom".into(),
                env: Vec::new(),
                base_url: None,
                available: true,
                binary_path: None,
                models,
            },
            Arc::new(ScriptedMockProvider {
                step: AtomicUsize::new(0),
                mode,
            }),
        );
        SessionEngine::new(
            SessionEngineConfig {
                default_directory: workspace,
                home_dir: dir.path().join("home"),
                config_dir: dir.path().join("config"),
                memory_data_dir: dir.path().join("data"),
                auto_approve_permissions: auto_approve,
            },
            db,
            providers,
            McpManager::new(),
        )
    }

    #[tokio::test]
    async fn runs_explicit_multi_step_tool_loop_persists_db_and_emits_sse() {
        let dir = TempDir::new().unwrap();
        let engine = make_engine(&dir, "tool-flow", true);
        let mut sse_rx = engine.bus().subscribe();

        let session = engine
            .create_session(&SessionCreateInput::default())
            .unwrap();
        engine
            .prompt(
                &session.id,
                SessionPromptInput {
                    text: "Write note.txt".into(),
                    ..SessionPromptInput::default()
                },
            )
            .await
            .unwrap();
        engine.wait(&session.id).await.unwrap();

        // File was actually created on disk by the built-in write tool!
        let written = std::fs::read_to_string(dir.path().join("workspace/note.txt")).unwrap();
        assert_eq!(written, "pure rust");

        // Verify persisted timeline: User -> Assistant(tool) -> Assistant(text) -> Idle
        let (messages, _) = engine.list_messages(&session.id, 50, 0, false).unwrap();
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0].message_type(), "user");
        assert_eq!(messages[1].message_type(), "assistant");
        assert_eq!(messages[2].message_type(), "assistant");
        assert_eq!(messages[3].message_type(), "idle");

        // Verify cumulative tokens recorded on session
        let refreshed = engine.get_session(&session.id).unwrap();
        assert_eq!(refreshed.tokens.input, 32);
        assert_eq!(refreshed.tokens.output, 18);
        assert_eq!(refreshed.outcome, Some(SessionOutcome::Succeeded));

        // Verify key SSE events streamed cleanly
        let mut seen_types = Vec::new();
        while let Ok(ev) = sse_rx.try_recv() {
            seen_types.push(ev.event_type);
        }
        assert!(
            seen_types
                .iter()
                .any(|t| t == event_types::SESSION_INBOX_ENQUEUED)
        );
        assert!(
            seen_types
                .iter()
                .any(|t| t == event_types::SESSION_TOOL_SUCCESS)
        );
        assert!(
            seen_types
                .iter()
                .any(|t| t == event_types::SESSION_TEXT_DELTA)
        );
        assert!(
            seen_types
                .iter()
                .any(|t| t == event_types::SESSION_EXECUTION_SUCCEEDED)
        );

        // Manual compaction summarizes context and shrinks subsequent context window
        engine
            .compact(&session.id, SessionCompactInput::default())
            .await
            .unwrap();
        engine.wait(&session.id).await.unwrap();
        let ctx = engine.load_context(&session.id).unwrap();
        assert_eq!(ctx[0].message_type(), "compaction");
    }

    #[tokio::test]
    async fn pauses_shell_tool_for_interactive_permission_reply_then_completes() {
        let dir = TempDir::new().unwrap();
        let engine = make_engine(&dir, "shell-permission", false);
        let mut sse_rx = engine.bus().subscribe();
        let session = engine
            .create_session(&SessionCreateInput::default())
            .unwrap();

        engine
            .prompt(
                &session.id,
                SessionPromptInput {
                    text: "Run echo".into(),
                    ..SessionPromptInput::default()
                },
            )
            .await
            .unwrap();

        // Wait for `permission.asked` SSE event (bounded timeout), then approve `once`.
        let req_id = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let ev = sse_rx.recv().await.unwrap();
                if ev.event_type == event_types::PERMISSION_ASKED {
                    break ev.data["id"].as_str().unwrap().to_owned();
                }
            }
        })
        .await
        .expect("timed out waiting for permission.asked");
        engine
            .permissions()
            .reply(&session.id, &req_id, PermissionReplyDecision::Once, None)
            .await
            .unwrap();

        engine.wait(&session.id).await.unwrap();
        let refreshed = engine.get_session(&session.id).unwrap();
        assert_eq!(refreshed.outcome, Some(SessionOutcome::Succeeded));
    }

    #[tokio::test]
    async fn retries_transient_http_502_silently_before_succeeding() {
        use std::sync::atomic::{AtomicU32, Ordering};

        struct FlakyProvider {
            attempts: AtomicU32,
        }

        #[async_trait::async_trait]
        impl LlmProvider for FlakyProvider {
            async fn stream(
                &self,
                _req: ChatRequest,
                tx: mpsc::Sender<ProviderResult<StreamChunk>>,
                _cancel: CancellationToken,
            ) -> ProviderResult<()> {
                let n = self.attempts.fetch_add(1, Ordering::SeqCst);
                if n < 2 {
                    return Err(pigu_providers::ProviderError::HttpStatus {
                        provider_id: "flaky".into(),
                        status: 502,
                        body: "bad gateway".into(),
                        retry_after_ms: Some(10),
                        should_retry: None,
                    });
                }
                let _ = tx
                    .send(Ok(StreamChunk::TextDelta("Recovered cleanly".into())))
                    .await;
                let _ = tx
                    .send(Ok(StreamChunk::Finish {
                        reason: "stop".into(),
                    }))
                    .await;
                Ok(())
            }
        }

        let dir = TempDir::new().unwrap();
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();
        let providers = ProviderRegistry::empty();
        let mut models = BTreeMap::new();
        models.insert(
            "flaky-1".into(),
            ModelInfo {
                id: "flaky-1".into(),
                provider_id: "flaky".into(),
                name: "Flaky 1".into(),
                protocol: Some(ProviderProtocol::OpenAiChat),
                model_type: "chat".into(),
                limit: ModelLimit::default(),
                cost: ModelCost::default(),
                capabilities: ModelCapabilities::default(),
                variants: Vec::new(),
                status: "active".into(),
            },
        );
        let flaky = Arc::new(FlakyProvider {
            attempts: AtomicU32::new(0),
        });
        providers.register_override(
            ProviderInfo {
                id: "flaky".into(),
                name: "Flaky".into(),
                source: "custom".into(),
                env: Vec::new(),
                base_url: None,
                available: true,
                binary_path: None,
                models,
            },
            flaky.clone(),
        );
        let engine = SessionEngine::new(
            SessionEngineConfig {
                default_directory: dir.path().to_path_buf(),
                home_dir: dir.path().join("home"),
                config_dir: dir.path().join("config"),
                memory_data_dir: dir.path().join("data"),
                auto_approve_permissions: true,
            },
            db,
            providers,
            McpManager::new(),
        );
        let session = engine
            .create_session(&SessionCreateInput::default())
            .unwrap();
        engine
            .prompt(
                &session.id,
                SessionPromptInput {
                    text: "ping".into(),
                    ..SessionPromptInput::default()
                },
            )
            .await
            .unwrap();
        engine.wait(&session.id).await.unwrap();
        assert_eq!(flaky.attempts.load(Ordering::SeqCst), 3);
        let refreshed = engine.get_session(&session.id).unwrap();
        assert_eq!(refreshed.outcome, Some(SessionOutcome::Succeeded));
    }

    #[tokio::test]
    async fn surfaces_retry_scheduled_from_attempt_three_and_recovers() {
        use std::sync::atomic::{AtomicU32, Ordering};

        struct PersistentFlakyProvider {
            attempts: AtomicU32,
        }

        #[async_trait::async_trait]
        impl LlmProvider for PersistentFlakyProvider {
            async fn stream(
                &self,
                _req: ChatRequest,
                tx: mpsc::Sender<ProviderResult<StreamChunk>>,
                _cancel: CancellationToken,
            ) -> ProviderResult<()> {
                let n = self.attempts.fetch_add(1, Ordering::SeqCst);
                if n < 3 {
                    return Err(pigu_providers::ProviderError::HttpStatus {
                        provider_id: "flaky3".into(),
                        status: 529,
                        body: "overloaded".into(),
                        retry_after_ms: Some(10),
                        should_retry: None,
                    });
                }
                let _ = tx
                    .send(Ok(StreamChunk::TextDelta("Recovered on attempt 4".into())))
                    .await;
                let _ = tx
                    .send(Ok(StreamChunk::Finish {
                        reason: "stop".into(),
                    }))
                    .await;
                Ok(())
            }
        }

        let dir = TempDir::new().unwrap();
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();
        let providers = ProviderRegistry::empty();
        let mut models = BTreeMap::new();
        models.insert(
            "flaky-3".into(),
            ModelInfo {
                id: "flaky-3".into(),
                provider_id: "flaky3".into(),
                name: "Flaky 3".into(),
                protocol: Some(ProviderProtocol::OpenAiChat),
                model_type: "chat".into(),
                limit: ModelLimit::default(),
                cost: ModelCost::default(),
                capabilities: ModelCapabilities::default(),
                variants: Vec::new(),
                status: "active".into(),
            },
        );
        let flaky = Arc::new(PersistentFlakyProvider {
            attempts: AtomicU32::new(0),
        });
        providers.register_override(
            ProviderInfo {
                id: "flaky3".into(),
                name: "Flaky 3".into(),
                source: "custom".into(),
                env: Vec::new(),
                base_url: None,
                available: true,
                binary_path: None,
                models,
            },
            flaky.clone(),
        );
        let engine = SessionEngine::new(
            SessionEngineConfig {
                default_directory: dir.path().to_path_buf(),
                home_dir: dir.path().join("home"),
                config_dir: dir.path().join("config"),
                memory_data_dir: dir.path().join("data"),
                auto_approve_permissions: true,
            },
            db,
            providers,
            McpManager::new(),
        );
        let mut rx = engine.bus().subscribe();
        let session = engine
            .create_session(&SessionCreateInput::default())
            .unwrap();
        engine
            .prompt(
                &session.id,
                SessionPromptInput {
                    text: "ping".into(),
                    ..SessionPromptInput::default()
                },
            )
            .await
            .unwrap();
        engine.wait(&session.id).await.unwrap();

        let mut retry_events = Vec::new();
        let mut step_started_count = 0usize;
        while let Ok(evt) = rx.try_recv() {
            if evt.event_type == event_types::SESSION_RETRY_SCHEDULED {
                retry_events.push(evt.data);
            }
            if evt.event_type == event_types::SESSION_STEP_STARTED {
                step_started_count += 1;
            }
        }
        assert_eq!(flaky.attempts.load(Ordering::SeqCst), 4);
        assert_eq!(
            retry_events.len(),
            1,
            "attempts 1-2 stay silent; attempt 3 surfaces session.retry.scheduled"
        );
        assert_eq!(retry_events[0]["attempt"], 3);
        assert_eq!(
            step_started_count, 2,
            "re-emits session.step.started to clear retry banner once retry launches"
        );
        let refreshed = engine.get_session(&session.id).unwrap();
        assert_eq!(refreshed.outcome, Some(SessionOutcome::Succeeded));
    }

    #[tokio::test]
    async fn continues_automatically_after_mid_stream_interruption() {
        use std::sync::atomic::{AtomicU32, Ordering};

        struct MidStreamDropProvider {
            calls: AtomicU32,
        }

        #[async_trait::async_trait]
        impl LlmProvider for MidStreamDropProvider {
            async fn stream(
                &self,
                req: ChatRequest,
                tx: mpsc::Sender<ProviderResult<StreamChunk>>,
                _cancel: CancellationToken,
            ) -> ProviderResult<()> {
                let n = self.calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    let _ = tx
                        .send(Ok(StreamChunk::TextDelta("First half ".into())))
                        .await;
                    return Err(pigu_providers::ProviderError::Parse(
                        "ECONNRESET: socket closed mid-stream".into(),
                    ));
                }
                // Second step should see the synthetic continuation cue after partial assistant text.
                let saw_synthetic = req.messages.iter().any(|m| match m {
                    ChatMessage::User(parts) => parts.iter().any(|p| match p {
                        UserContentPart::Text(t) => t.contains("previous response was interrupted"),
                        UserContentPart::ImageBase64 { .. } => false,
                    }),
                    _ => false,
                });
                assert!(saw_synthetic, "continuation prompt must be present");
                let _ = tx
                    .send(Ok(StreamChunk::TextDelta("second half done.".into())))
                    .await;
                let _ = tx
                    .send(Ok(StreamChunk::Finish {
                        reason: "stop".into(),
                    }))
                    .await;
                Ok(())
            }
        }

        let dir = TempDir::new().unwrap();
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();
        let providers = ProviderRegistry::empty();
        let mut models = BTreeMap::new();
        models.insert(
            "drop-1".into(),
            ModelInfo {
                id: "drop-1".into(),
                provider_id: "drop".into(),
                name: "Drop 1".into(),
                protocol: Some(ProviderProtocol::OpenAiChat),
                model_type: "chat".into(),
                limit: ModelLimit::default(),
                cost: ModelCost::default(),
                capabilities: ModelCapabilities::default(),
                variants: Vec::new(),
                status: "active".into(),
            },
        );
        let provider = Arc::new(MidStreamDropProvider {
            calls: AtomicU32::new(0),
        });
        providers.register_override(
            ProviderInfo {
                id: "drop".into(),
                name: "Drop".into(),
                source: "custom".into(),
                env: Vec::new(),
                base_url: None,
                available: true,
                binary_path: None,
                models,
            },
            provider.clone(),
        );
        let engine = SessionEngine::new(
            SessionEngineConfig {
                default_directory: dir.path().to_path_buf(),
                home_dir: dir.path().join("home"),
                config_dir: dir.path().join("config"),
                memory_data_dir: dir.path().join("data"),
                auto_approve_permissions: true,
            },
            db,
            providers,
            McpManager::new(),
        );
        let session = engine
            .create_session(&SessionCreateInput::default())
            .unwrap();
        engine
            .prompt(
                &session.id,
                SessionPromptInput {
                    text: "write a paragraph".into(),
                    ..SessionPromptInput::default()
                },
            )
            .await
            .unwrap();
        engine.wait(&session.id).await.unwrap();

        assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
        let refreshed = engine.get_session(&session.id).unwrap();
        assert_eq!(refreshed.outcome, Some(SessionOutcome::Succeeded));
        let (msgs, _) = engine.list_messages(&session.id, 20, 0, false).unwrap();
        let assistant_texts: Vec<String> = msgs
            .iter()
            .filter_map(|m| match m {
                SessionMessage::Assistant { content, .. } => content.iter().find_map(|c| match c {
                    AssistantContent::Text { text, .. } => Some(text.clone()),
                    _ => None,
                }),
                _ => None,
            })
            .collect();
        assert_eq!(assistant_texts, vec!["First half ", "second half done."]);
    }

    #[tokio::test]
    async fn streams_and_persists_provider_executed_native_tool_cards_in_order() {
        use std::sync::atomic::AtomicU32;

        struct NativeCardProvider {
            calls: AtomicU32,
        }
        #[async_trait::async_trait]
        impl LlmProvider for NativeCardProvider {
            async fn stream(
                &self,
                _req: ChatRequest,
                tx: mpsc::Sender<ProviderResult<StreamChunk>>,
                _cancel: CancellationToken,
            ) -> ProviderResult<()> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let _ = tx
                    .send(Ok(StreamChunk::TextDelta("Checking README.".into())))
                    .await;
                let _ = tx
                    .send(Ok(StreamChunk::NativeToolStart {
                        id: "nat_1".into(),
                        name: "shell".into(),
                        input: json!({ "command": "echo HI" }),
                        metadata: json!({ "provider": "codex" }),
                    }))
                    .await;
                let _ = tx
                    .send(Ok(StreamChunk::NativeToolFinish {
                        id: "nat_1".into(),
                        name: "shell".into(),
                        input: json!({ "command": "echo HI" }),
                        output: "HI\n".into(),
                        metadata: json!({ "status": "exited", "exit": 0, "command": "echo HI" }),
                        error: None,
                    }))
                    .await;
                let _ = tx
                    .send(Ok(StreamChunk::TextDelta("All done.".into())))
                    .await;
                let _ = tx
                    .send(Ok(StreamChunk::Finish {
                        reason: "stop".into(),
                    }))
                    .await;
                Ok(())
            }
        }

        let dir = TempDir::new().unwrap();
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();
        let providers = ProviderRegistry::empty();
        let mut models = BTreeMap::new();
        models.insert(
            "codex/mock".into(),
            ModelInfo {
                id: "codex/mock".into(),
                provider_id: "local".into(),
                name: "Codex Mock".into(),
                protocol: None,
                model_type: "chat".into(),
                limit: ModelLimit::default(),
                cost: ModelCost::default(),
                capabilities: ModelCapabilities::default(),
                variants: Vec::new(),
                status: "active".into(),
            },
        );
        let provider = Arc::new(NativeCardProvider {
            calls: AtomicU32::new(0),
        });
        providers.register_override(
            ProviderInfo {
                id: "local".into(),
                name: "Local".into(),
                source: "local".into(),
                env: Vec::new(),
                base_url: None,
                available: true,
                binary_path: None,
                models,
            },
            provider.clone(),
        );
        let engine = SessionEngine::new(
            SessionEngineConfig {
                default_directory: dir.path().to_path_buf(),
                home_dir: dir.path().join("home"),
                config_dir: dir.path().join("config"),
                memory_data_dir: dir.path().join("data"),
                auto_approve_permissions: true,
            },
            db,
            providers,
            McpManager::new(),
        );
        let mut sse = engine.bus().subscribe();
        let session = engine
            .create_session(&SessionCreateInput::default())
            .unwrap();
        engine
            .prompt(
                &session.id,
                SessionPromptInput {
                    text: "run check".into(),
                    ..SessionPromptInput::default()
                },
            )
            .await
            .unwrap();
        engine.wait(&session.id).await.unwrap();

        // Must NOT trigger a second engine tool-execution step!
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);

        let mut evt_types = Vec::new();
        while let Ok(env) = sse.try_recv() {
            evt_types.push(env.event_type);
        }
        assert!(
            evt_types
                .iter()
                .any(|t| t == event_types::SESSION_TOOL_CALLED)
        );
        assert!(
            evt_types
                .iter()
                .any(|t| t == event_types::SESSION_TOOL_SUCCESS)
        );

        let (msgs, _) = engine.list_messages(&session.id, 10, 0, false).unwrap();
        let content = msgs
            .iter()
            .find_map(|m| match m {
                SessionMessage::Assistant { content, .. } => Some(content),
                _ => None,
            })
            .expect("assistant message present");
        assert_eq!(content.len(), 3);
        assert!(
            matches!(&content[0], AssistantContent::Text { text, .. } if text == "Checking README.")
        );
        assert!(matches!(
            &content[1],
            AssistantContent::Tool {
                id,
                name,
                state: ToolCallState::Completed { content: out, .. },
                ..
            } if id == "nat_1" && name == "shell" && matches!(out.first(), Some(ToolOutputContent::Text { text }) if text == "HI\n")
        ));
        assert!(matches!(&content[2], AssistantContent::Text { text, .. } if text == "All done."));
    }

    #[tokio::test]
    async fn multi_turn_revert_restores_files_clears_native_session_and_resyncs_context() {
        use std::process::Command;
        use std::sync::atomic::AtomicUsize;

        struct NativeEditMockProvider {
            calls: AtomicUsize,
            seen_native_ids: std::sync::Mutex<Vec<Option<String>>>,
            seen_message_counts: std::sync::Mutex<Vec<usize>>,
        }

        #[async_trait::async_trait]
        impl LlmProvider for NativeEditMockProvider {
            async fn stream(
                &self,
                request: ChatRequest,
                tx: mpsc::Sender<ProviderResult<StreamChunk>>,
                _cancel: CancellationToken,
            ) -> ProviderResult<()> {
                let n = self.calls.fetch_add(1, Ordering::SeqCst);
                self.seen_native_ids
                    .lock()
                    .unwrap()
                    .push(request.native_session_id.clone());
                self.seen_message_counts
                    .lock()
                    .unwrap()
                    .push(request.messages.len());

                match n {
                    0 => {
                        // Turn 1: simulate native CLI modifying app.txt to v1 and emitting thread ID
                        std::fs::write(request.cwd.join("app.txt"), "turn1\n").unwrap();
                        let _ = tx
                            .send(Ok(StreamChunk::NativeSessionId("upstream_thread_1".into())))
                            .await;
                        let _ = tx
                            .send(Ok(StreamChunk::TextDelta("wrote turn1".into())))
                            .await;
                    }
                    1 => {
                        // Turn 2: simulate native CLI modifying app.txt to v2 + creating extra.txt
                        std::fs::write(request.cwd.join("app.txt"), "turn2\n").unwrap();
                        std::fs::write(request.cwd.join("extra.txt"), "temp\n").unwrap();
                        let _ = tx
                            .send(Ok(StreamChunk::TextDelta("wrote turn2".into())))
                            .await;
                    }
                    _ => {
                        // Turn 2 (replacement after revert): native CLI should start a fresh thread!
                        std::fs::write(request.cwd.join("app.txt"), "turn2_alt\n").unwrap();
                        let _ = tx
                            .send(Ok(StreamChunk::NativeSessionId("upstream_thread_2".into())))
                            .await;
                        let _ = tx
                            .send(Ok(StreamChunk::TextDelta("wrote turn2_alt".into())))
                            .await;
                    }
                }
                let _ = tx
                    .send(Ok(StreamChunk::Finish {
                        reason: "stop".into(),
                    }))
                    .await;
                Ok(())
            }
        }

        let dir = TempDir::new().unwrap();
        let workspace = dir.path().join("repo");
        std::fs::create_dir_all(&workspace).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(&workspace)
                .status()
                .unwrap()
                .success()
        );
        Command::new("git")
            .args(["config", "user.email", "test@pigu.local"])
            .current_dir(&workspace)
            .status()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "Pigu Test"])
            .current_dir(&workspace)
            .status()
            .unwrap();
        std::fs::write(workspace.join("app.txt"), "initial\n").unwrap();
        Command::new("git")
            .args(["add", "."])
            .current_dir(&workspace)
            .status()
            .unwrap();
        Command::new("git")
            .args(["commit", "-q", "-m", "init"])
            .current_dir(&workspace)
            .status()
            .unwrap();

        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();
        let providers = ProviderRegistry::empty();
        let mut models = BTreeMap::new();
        models.insert(
            "codex/gpt-6.2-sol".into(),
            ModelInfo {
                id: "codex/gpt-6.2-sol".into(),
                provider_id: "local".into(),
                name: "Codex".into(),
                protocol: None,
                model_type: "chat".into(),
                limit: ModelLimit::default(),
                cost: ModelCost::default(),
                capabilities: ModelCapabilities::default(),
                variants: Vec::new(),
                status: "active".into(),
            },
        );
        let provider = Arc::new(NativeEditMockProvider {
            calls: AtomicUsize::new(0),
            seen_native_ids: std::sync::Mutex::new(Vec::new()),
            seen_message_counts: std::sync::Mutex::new(Vec::new()),
        });
        providers.register_override(
            ProviderInfo {
                id: "local".into(),
                name: "Local CLI".into(),
                source: "local".into(),
                env: Vec::new(),
                base_url: None,
                available: true,
                binary_path: None,
                models,
            },
            provider.clone(),
        );

        let engine = SessionEngine::new(
            SessionEngineConfig {
                default_directory: workspace.clone(),
                home_dir: dir.path().join("home"),
                config_dir: dir.path().join("config"),
                memory_data_dir: dir.path().join("data"),
                auto_approve_permissions: true,
            },
            db,
            providers,
            McpManager::new(),
        );
        let session = engine
            .create_session(&SessionCreateInput::default())
            .unwrap();

        // Turn 1
        let turn1_id = engine
            .prompt(
                &session.id,
                SessionPromptInput {
                    text: "edit v1".into(),
                    ..SessionPromptInput::default()
                },
            )
            .await
            .unwrap();
        engine.wait(&session.id).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(workspace.join("app.txt")).unwrap(),
            "turn1\n"
        );

        // Turn 2
        let turn2_id = engine
            .prompt(
                &session.id,
                SessionPromptInput {
                    text: "edit v2".into(),
                    ..SessionPromptInput::default()
                },
            )
            .await
            .unwrap();
        engine.wait(&session.id).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(workspace.join("app.txt")).unwrap(),
            "turn2\n"
        );
        assert!(workspace.join("extra.txt").exists());
        assert!(turn1_id < turn2_id);

        // Stage revert to Turn 2 -> workspace files roll back to Turn 1's state!
        let staged = engine
            .revert_stage(
                &session.id,
                SessionRevertStageInput {
                    message_id: turn2_id.clone(),
                    files: Some(true),
                },
            )
            .await
            .unwrap();
        assert_eq!(staged.message_id, turn2_id);
        assert_eq!(
            std::fs::read_to_string(workspace.join("app.txt")).unwrap(),
            "turn1\n"
        );
        assert!(!workspace.join("extra.txt").exists());
        assert!(staged.files.as_ref().is_some_and(|f| f.len() == 2));

        // Redo (clear) -> Turn 2's workspace files come right back!
        engine.revert_clear(&session.id).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(workspace.join("app.txt")).unwrap(),
            "turn2\n"
        );
        assert!(workspace.join("extra.txt").exists());

        // Stage revert to Turn 2 again, then send a brand-new Turn 2 (auto-commits revert!).
        let _ = engine
            .revert_stage(
                &session.id,
                SessionRevertStageInput {
                    message_id: turn2_id.clone(),
                    files: Some(true),
                },
            )
            .await
            .unwrap();
        let _ = engine
            .prompt(
                &session.id,
                SessionPromptInput {
                    text: "edit v2 alt".into(),
                    ..SessionPromptInput::default()
                },
            )
            .await
            .unwrap();
        engine.wait(&session.id).await.unwrap();

        assert_eq!(
            std::fs::read_to_string(workspace.join("app.txt")).unwrap(),
            "turn2_alt\n"
        );
        assert!(!workspace.join("extra.txt").exists());

        // Verify native CLI thread lifecycle:
        // Call 0 (Turn 1): native_session_id = None -> binds "upstream_thread_1"
        // Call 1 (Turn 2): native_session_id = Some("upstream_thread_1")
        // Call 2 (Post-revert Turn 2 alt): native_session_id = None (detached!) and receives
        // ONLY Turn 1 + new Turn 2 alt (3 chat messages: User1, Asst1, User2_alt)!
        let seen_ids = provider.seen_native_ids.lock().unwrap().clone();
        assert_eq!(seen_ids, vec![None, Some("upstream_thread_1".into()), None]);
        let seen_counts = provider.seen_message_counts.lock().unwrap().clone();
        assert_eq!(seen_counts, vec![1, 3, 3]);

        // After Turn 2 alt completes, session binds the new upstream thread ID!
        let final_session = engine.get_session(&session.id).unwrap();
        assert_eq!(
            final_session
                .metadata
                .as_ref()
                .and_then(|m| m.get("nativeSessionID"))
                .and_then(Value::as_str),
            Some("upstream_thread_2")
        );

        // Per-turn diff (`?from=turn1_id`) returns only Turn 1's change (`app.txt`), NOT Turn 2's!
        let turn1_diffs = engine
            .session_diff(&session.id, Some(&turn1_id), None, Some(3))
            .await
            .unwrap()
            .expect("turn 1 snapshot diff present");
        assert_eq!(turn1_diffs.len(), 1);
        assert_eq!(turn1_diffs[0].file, "app.txt");
    }

    #[tokio::test]
    async fn forwards_attached_skills_file_line_ranges_plan_mode_and_memories_to_native_cli() {
        struct CaptureNativeReqProvider {
            captured: std::sync::Mutex<Option<ChatRequest>>,
        }

        #[async_trait::async_trait]
        impl LlmProvider for CaptureNativeReqProvider {
            async fn stream(
                &self,
                request: ChatRequest,
                tx: mpsc::Sender<ProviderResult<StreamChunk>>,
                _cancel: CancellationToken,
            ) -> ProviderResult<()> {
                *self.captured.lock().unwrap() = Some(request);
                let _ = tx.send(Ok(StreamChunk::TextDelta("planned".into()))).await;
                let _ = tx
                    .send(Ok(StreamChunk::Finish {
                        reason: "stop".into(),
                    }))
                    .await;
                Ok(())
            }
        }

        let dir = TempDir::new().unwrap();
        let workspace = dir.path().join("proj");
        std::fs::create_dir_all(workspace.join("src")).unwrap();
        std::fs::create_dir_all(workspace.join(".agents/skills/rust-check")).unwrap();
        std::fs::write(
            workspace.join("src/demo.rs"),
            "fn one() {}\nfn two() {}\nfn three() {}\nfn four() {}\n",
        )
        .unwrap();
        std::fs::write(
            workspace.join(".agents/skills/rust-check/SKILL.md"),
            "---\nname: Rust Check\ndescription: Check Rust\n---\nAlways run cargo clippy.\n",
        )
        .unwrap();

        let data_dir = dir.path().join("data");
        let memory_store = MemoryStore::new(MemoryStoreConfig {
            data_dir: data_dir.clone(),
            home_dir: dir.path().join("home"),
            config_dir: dir.path().join("config"),
        });
        memory_store
            .upsert(
                &workspace.display().to_string(),
                &pigu_schema::memory::MemoryUpsertInput {
                    id: None,
                    scope: pigu_schema::memory::MemoryScope::Global,
                    directory: None,
                    file_name: None,
                    title: "Team Rule".into(),
                    description: None,
                    content: "Never use unwrap in production.".into(),
                    category: None,
                    tags: None,
                    enabled: Some(true),
                    pinned: None,
                    source: None,
                    session_id: None,
                },
            )
            .unwrap();

        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();
        let providers = ProviderRegistry::empty();
        let mut models = BTreeMap::new();
        models.insert(
            "codex/gpt-6.2-sol".into(),
            ModelInfo {
                id: "codex/gpt-6.2-sol".into(),
                provider_id: "local".into(),
                name: "Codex".into(),
                protocol: None,
                model_type: "chat".into(),
                limit: ModelLimit::default(),
                cost: ModelCost::default(),
                capabilities: ModelCapabilities::default(),
                variants: Vec::new(),
                status: "active".into(),
            },
        );
        let provider = Arc::new(CaptureNativeReqProvider {
            captured: std::sync::Mutex::new(None),
        });
        providers.register_override(
            ProviderInfo {
                id: "local".into(),
                name: "Local".into(),
                source: "local".into(),
                env: Vec::new(),
                base_url: None,
                available: true,
                binary_path: None,
                models,
            },
            provider.clone(),
        );

        let engine = SessionEngine::new(
            SessionEngineConfig {
                default_directory: workspace.clone(),
                home_dir: dir.path().join("home"),
                config_dir: dir.path().join("config"),
                memory_data_dir: data_dir,
                auto_approve_permissions: true,
            },
            db,
            providers,
            McpManager::new(),
        );

        let session = engine
            .create_session(&SessionCreateInput {
                agent: Some("plan".into()),
                ..SessionCreateInput::default()
            })
            .unwrap();
        let file_uri = format!(
            "file://{}?start=2&end=3",
            workspace.join("src/demo.rs").display()
        );
        engine
            .prompt(
                &session.id,
                SessionPromptInput {
                    text: "Review these lines".into(),
                    files: vec![PromptFileAttachment {
                        uri: file_uri,
                        name: Some("demo.rs".into()),
                        mime: Some("text/plain".into()),
                        ..PromptFileAttachment::default()
                    }],
                    skills: vec![pigu_schema::session::PromptSkillAttachment {
                        id: "rust-check".into(),
                        name: Some("Rust Check".into()),
                        text: None,
                        mention: None,
                    }],
                    ..SessionPromptInput::default()
                },
            )
            .await
            .unwrap();
        engine.wait(&session.id).await.unwrap();

        let captured = provider
            .captured
            .lock()
            .unwrap()
            .clone()
            .expect("native request captured");
        let native_ctx = captured
            .native_context
            .expect("native_context must be populated for local CLI models");
        assert!(native_ctx.plan_mode, "plan agent must set plan_mode=true");
        assert!(
            native_ctx
                .memories
                .as_deref()
                .is_some_and(|m| m.contains("Never use unwrap in production.")),
            "enabled Pigu memories must be forwarded into native_context"
        );

        let joined: String = match &captured.messages[0] {
            ChatMessage::User(parts) => parts
                .iter()
                .filter_map(|p| match p {
                    UserContentPart::Text(t) => Some(t.as_str()),
                    UserContentPart::ImageBase64 { .. } => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
            other => {
                assert!(
                    matches!(other, ChatMessage::User(_)),
                    "expected user message, got {other:?}"
                );
                String::new()
            }
        };
        assert!(
            joined.contains("<skill name=\"rust-check\""),
            "attached skill chip must be expanded: {joined}"
        );
        assert!(
            joined.contains("Always run cargo clippy."),
            "skill body must be injected: {joined}"
        );
        assert!(
            joined.contains("path=\"src/demo.rs\" lines=\"2-3\""),
            "attached @file must preserve relative path and line range: {joined}"
        );
        assert!(joined.contains("2: fn two() {}") && joined.contains("3: fn three() {}"));
    }
}
