//! Explicit single-step session execution engine, durable inbox promoter, compaction, and
//! process-local [`SessionEngine`] run coordinator.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use pigu_db::{
    DbError, EnqueueInboxOutcome, PiguDb, SessionListFilter, generate_ascending_message_id,
    owned_external_ids_for_native_session, record_owned_native_session,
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
use pigu_schema::provider::{AgentInfo, ModelRef};
use pigu_schema::sdk::AgentUpsertInput;
use pigu_schema::session::{
    AssistantContent, AssistantTime, CreatedTime, ExternalSourceApp, InboxDelivery,
    PromptFileAttachment, ReasoningTime, ResponseFormat, SessionCompactInput, SessionCreateInput,
    SessionError, SessionInboxItem, SessionInfo, SessionMessage, SessionOutcome,
    SessionPromptInput, SessionRevert, SessionRevertStageInput, SessionSyntheticInput,
    SessionUpdateInput, ShellTime, StepSnapshot, TokenUsage, ToolCallState, ToolOutputContent,
    ToolProfile, ToolTime,
};
use pigu_schema::swarm::{
    SWARM_MEMBER_METADATA_KEY, SWARM_ROLE_METADATA_KEY, SWARM_ROOT_SESSION_METADATA_KEY,
};
use pigu_schema::vcs::FileDiffInfo;
use pigu_tools::{McpManager, TodoStore, ToolContext, ToolExtensions, ToolRegistry};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use tracing::{Instrument as _, debug, info_span, warn};
use uuid::Uuid;

use crate::agent::AgentRegistry;
use crate::bus::EventBus;
use crate::context::{ContextInjectRequest, ContextInjector};
use crate::error::{CoreError, CoreResult};
use crate::form::FormBroker;
use crate::mcp_bridge::{BuiltinMcpBridge, McpBridgeLeaseSpec};
use crate::permission::PermissionBroker;
use crate::sdk_tool::SdkToolBroker;
use crate::store::{SessionStore, SqliteSessionStore};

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
    /// User home directory (used for skills, memory, native CLIs).
    pub home_dir: PathBuf,
    /// Pigu configuration directory (`~/.config/pigu`).
    pub config_dir: PathBuf,
    /// Visual Markdown memory data directory (`~/.local/share/pigu`).
    pub memory_data_dir: PathBuf,
    /// Automatically allow all permission requests (useful for non-interactive CLI `--yes` or tests).
    pub auto_approve_permissions: bool,
    /// Enable local filesystem discovery (skills directories, VS Code loopback bridge, Swarm
    /// board files, and local `file://` / workspace-path prompt attachments). Defaults to `true`
    /// for desktop/CLI; set `false` in multi-tenant embedded server mode.
    pub enable_local_fs_discovery: bool,
    /// Enable local Markdown memory store disk reads (`MemoryStore::snapshot`). Defaults to `true`
    /// for desktop/CLI; set `false` in embedded server mode.
    pub enable_local_memory_store: bool,
    /// Enable shadow-Git workspace snapshots before/after each step (`SnapshotStore::capture`).
    /// Defaults to `true` for desktop/CLI; set `false` in embedded server mode.
    pub enable_shadow_git_snapshots: bool,
    /// Optional defensive character budget applied when feeding tool text results back to the LLM
    /// (preserves persisted `ToolOutput.metadata` intact for UI rendering). `None` disables capping.
    pub max_tool_result_chars: Option<usize>,
}

impl Default for SessionEngineConfig {
    fn default() -> Self {
        Self {
            default_directory: PathBuf::from("."),
            home_dir: PathBuf::new(),
            config_dir: PathBuf::new(),
            memory_data_dir: PathBuf::new(),
            auto_approve_permissions: false,
            enable_local_fs_discovery: true,
            enable_local_memory_store: true,
            enable_shadow_git_snapshots: true,
            max_tool_result_chars: None,
        }
    }
}

impl SessionEngineConfig {
    /// Preset configuration for stateless multi-tenant embedded servers (zero local disk discovery,
    /// zero local memory reads, zero shadow-Git snapshots, auto-approved tool execution).
    #[must_use]
    pub fn embedded_server() -> Self {
        Self {
            default_directory: PathBuf::from("."),
            home_dir: PathBuf::new(),
            config_dir: PathBuf::new(),
            memory_data_dir: PathBuf::new(),
            auto_approve_permissions: true,
            enable_local_fs_discovery: false,
            enable_local_memory_store: false,
            enable_shadow_git_snapshots: false,
            max_tool_result_chars: None,
        }
    }
}

/// Per-turn execution controls supplied by embedded server callers to [`SessionEngine::run_turn`].
#[derive(Debug, Default, Clone)]
pub struct RunTurnOptions {
    /// Optional external cancellation token (e.g. driven by HTTP disconnect or cross-Pod Redis Pub/Sub).
    pub cancel: Option<CancellationToken>,
    /// Type-safe host extensions forwarded to [`ContextInjector`] and every [`ToolContext`] in this turn.
    pub extensions: Arc<ToolExtensions>,
    /// Optional per-turn tool allowlist override (still strictly bounded by server `ToolProfile`
    /// ceiling and session `disabledTools`).
    pub allowed_tools_override: Option<Vec<String>>,
}

/// Terminal summary returned once [`SessionEngine::run_turn`] has persisted all messages,
/// emitted terminal events, and released the local active execution slot.
#[derive(Debug, Clone)]
pub struct RunTurnOutcome {
    /// Durable inbox / user message ID admitted for this turn.
    pub message_id: String,
    /// Terminal execution outcome (`Succeeded`, `Interrupted`, or `Failed`).
    pub outcome: SessionOutcome,
    /// `true` when the turn ended early because a tool returned `ToolOutput.suspend_turn = true`.
    pub suspended: bool,
    /// Cumulative token usage across all LLM steps executed in this turn.
    pub usage: TokenUsage,
    /// Cumulative estimated cost (USD) across all LLM steps executed in this turn.
    pub cost: f64,
    /// Structured error when `outcome == SessionOutcome::Failed`.
    pub error: Option<SessionError>,
}

#[derive(Clone, Default)]
struct TurnRuntimeContext {
    extensions: Arc<ToolExtensions>,
    allowed_tools_override: Option<Vec<String>>,
}

struct DrainLaunch {
    session_id: String,
    cancel: CancellationToken,
    shutdown_flag: Arc<AtomicBool>,
    done_tx: watch::Sender<bool>,
    pending_rewake: Arc<AtomicBool>,
    force_resume: bool,
    runtime: TurnRuntimeContext,
}

struct StepExecutionParams<'a> {
    step_index: u32,
    allow_mid_stream_continue: bool,
    suppress_tools: bool,
    runtime: &'a TurnRuntimeContext,
}

struct DrainOutcome {
    outcome: SessionOutcome,
    suspended: bool,
    usage: TokenUsage,
    cost: f64,
    error: Option<SessionError>,
}

struct ActiveDrain {
    cancel: CancellationToken,
    shutdown_flag: Arc<AtomicBool>,
    done_rx: watch::Receiver<bool>,
    pending_rewake: Arc<AtomicBool>,
}

struct ActiveDrainGuard {
    active: Arc<StdMutex<BTreeMap<String, ActiveDrain>>>,
    session_id: String,
    done_tx: watch::Sender<bool>,
    armed: bool,
}

impl ActiveDrainGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ActiveDrainGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Ok(mut guard) = self.active.lock() {
            guard.remove(&self.session_id);
        }
        let _ = self.done_tx.send(true);
    }
}

/// Core Pigu session engine coordinating durable state ([`SessionStore`]), SSE events, tools, MCP,
/// permissions, forms, and explicit single-step LLM execution.
#[derive(Clone)]
pub struct SessionEngine {
    inner: Arc<EngineInner>,
}

struct EngineInner {
    config: SessionEngineConfig,
    store: Arc<dyn SessionStore>,
    db: Option<PiguDb>,
    context_injector: Option<Arc<dyn ContextInjector>>,
    bus: EventBus,
    providers: ProviderRegistry,
    agents: AgentRegistry,
    tools: ToolRegistry,
    sdk_tools: SdkToolBroker,
    mcp_bridge: BuiltinMcpBridge,
    permissions: PermissionBroker,
    forms: FormBroker,
    memory: MemoryStore,
    skill_config: SkillDiscoveryConfig,
    snapshots: SnapshotStore,
    todos: TodoStore,
    default_tool_profile: RwLock<ToolProfile>,
    default_namespace: RwLock<Option<String>>,
    active: Arc<StdMutex<BTreeMap<String, ActiveDrain>>>,
    shutting_down: AtomicBool,
}

impl SessionEngine {
    /// Constructs a new [`SessionEngine`] wiring SQLite [`PiguDb`], SSE bus, providers, default
    /// tools, MCP, permissions, and forms (standard desktop / CLI / standalone server mode).
    #[must_use]
    pub fn new(
        config: SessionEngineConfig,
        db: PiguDb,
        providers: ProviderRegistry,
        mcp: McpManager,
    ) -> Self {
        let store: Arc<dyn SessionStore> = Arc::new(SqliteSessionStore::new(db.clone()));
        Self::from_parts(
            config,
            store,
            Some(db),
            providers,
            ToolRegistry::with_defaults(mcp),
            None,
        )
    }

    /// Constructs an embedded [`SessionEngine`] backed by an arbitrary async [`SessionStore`],
    /// explicit [`ToolRegistry`] (e.g. [`ToolRegistry::empty`]), and optional [`ContextInjector`].
    #[must_use]
    pub fn with_store(
        config: SessionEngineConfig,
        store: Arc<dyn SessionStore>,
        providers: ProviderRegistry,
        tools: ToolRegistry,
        context_injector: Option<Arc<dyn ContextInjector>>,
    ) -> Self {
        Self::from_parts(config, store, None, providers, tools, context_injector)
    }

    fn from_parts(
        config: SessionEngineConfig,
        store: Arc<dyn SessionStore>,
        db: Option<PiguDb>,
        providers: ProviderRegistry,
        tools: ToolRegistry,
        context_injector: Option<Arc<dyn ContextInjector>>,
    ) -> Self {
        let bus = EventBus::default();
        let agents = AgentRegistry::with_builtins();
        let sdk_tools = SdkToolBroker::new(tools.clone(), bus.clone());
        let mcp_bridge = BuiltinMcpBridge::new(tools.clone());
        let permissions = PermissionBroker::new(
            Arc::clone(&store),
            bus.clone(),
            agents.clone(),
            config.auto_approve_permissions,
        );
        let forms = FormBroker::new(Arc::clone(&store), bus.clone());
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
                store,
                db,
                context_injector,
                bus,
                providers,
                agents,
                tools,
                sdk_tools,
                mcp_bridge,
                permissions,
                forms,
                memory,
                skill_config,
                snapshots,
                todos: TodoStore::new(),
                default_tool_profile: RwLock::new(ToolProfile::Full),
                default_namespace: RwLock::new(None),
                active: Arc::new(StdMutex::new(BTreeMap::new())),
                shutting_down: AtomicBool::new(false),
            }),
        }
    }

    /// Sets the process-wide default/ceiling [`ToolProfile`] (`Full`, `Chat`, or `None`).
    /// Sessions may further restrict tools, but cannot weaken this ceiling.
    pub fn set_default_tool_profile(&self, profile: ToolProfile) {
        if let Ok(mut guard) = self.inner.default_tool_profile.write() {
            *guard = profile;
        }
    }

    /// Returns the process-wide default/ceiling [`ToolProfile`].
    #[must_use]
    pub fn default_tool_profile(&self) -> ToolProfile {
        self.inner
            .default_tool_profile
            .read()
            .map(|g| *g)
            .unwrap_or_default()
    }

    /// Sets the default isolation namespace applied to sessions created without an explicit namespace.
    pub fn set_default_namespace(&self, namespace: Option<&str>) {
        let normalized = namespace.and_then(MemoryStore::sanitize_namespace);
        if let Ok(mut guard) = self.inner.default_namespace.write() {
            *guard = normalized;
        }
    }

    /// Returns the process-wide default isolation namespace, if configured.
    #[must_use]
    pub fn default_namespace(&self) -> Option<String> {
        self.inner
            .default_namespace
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    /// Reference to the visual Markdown [`MemoryStore`].
    #[must_use]
    pub fn memory(&self) -> &MemoryStore {
        &self.inner.memory
    }

    /// Reference to the underlying SQLite database, when constructed via [`SessionEngine::new`].
    #[must_use]
    pub fn db(&self) -> Option<&PiguDb> {
        self.inner.db.as_ref()
    }

    /// Reference to the active async [`SessionStore`].
    #[must_use]
    pub fn store(&self) -> &Arc<dyn SessionStore> {
        &self.inner.store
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

    /// Reference to the cross-language [`SdkToolBroker`].
    #[must_use]
    pub fn sdk_tools(&self) -> &SdkToolBroker {
        &self.inner.sdk_tools
    }

    /// Dynamically registers or updates a custom agent and publishes `agent.updated`.
    pub fn register_agent(&self, input: AgentUpsertInput) -> CoreResult<AgentInfo> {
        let info = self.inner.agents.register(input)?;
        let default_dir = self.inner.config.default_directory.display().to_string();
        self.inner.bus.publish(
            event_types::AGENT_UPDATED,
            Some(&default_dir),
            json!({ "action": "registered", "agent": info }),
        );
        Ok(info)
    }

    /// Removes a dynamically registered custom agent and publishes `agent.updated`.
    pub fn remove_agent(&self, id: &str) -> CoreResult<()> {
        self.inner.agents.remove(id)?;
        let default_dir = self.inner.config.default_directory.display().to_string();
        self.inner.bus.publish(
            event_types::AGENT_UPDATED,
            Some(&default_dir),
            json!({ "action": "removed", "id": id }),
        );
        Ok(())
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
    pub async fn create_session(&self, input: &SessionCreateInput) -> CoreResult<SessionInfo> {
        let fallback = self.inner.config.default_directory.display().to_string();
        let existed = if let Some(id) = input.id.as_deref() {
            self.inner
                .store
                .get_session(id)
                .await
                .ok()
                .flatten()
                .is_some()
        } else {
            false
        };
        let mut normalized = input.clone();
        let resolved_ns = normalized
            .namespace
            .as_deref()
            .and_then(MemoryStore::sanitize_namespace)
            .or_else(|| self.default_namespace());
        normalized.namespace.clone_from(&resolved_ns);

        let mut meta_map = match normalized.metadata.take() {
            Some(Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        };
        if let Some(system_prompt) = normalized
            .system
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
        {
            meta_map.insert("systemPrompt".to_owned(), Value::String(system_prompt));
        }
        if let Some(ref ns) = resolved_ns {
            meta_map.insert("namespace".to_owned(), Value::String(ns.clone()));
        }
        if let Some(profile) = normalized.tool_profile {
            meta_map.insert(
                "piguToolProfile".to_owned(),
                Value::String(profile.as_str().to_owned()),
            );
        }
        if let Some(ref allowed) = normalized.allowed_tools {
            meta_map.insert("piguAllowedTools".to_owned(), json!(allowed));
        }
        if let Some(ref disabled) = normalized.disabled_tools {
            meta_map.insert("piguDisabledTools".to_owned(), json!(disabled));
        }
        if let Some(ref fmt) = normalized.response_format
            && let Ok(val) = serde_json::to_value(fmt)
        {
            meta_map.insert("piguResponseFormat".to_owned(), val);
        }
        if !meta_map.is_empty() {
            normalized.metadata = Some(Value::Object(meta_map));
        }
        let session = self
            .inner
            .store
            .create_session(&normalized, &fallback)
            .await
            .map_err(map_db_err)?;
        if !existed {
            let mut payload = serde_json::to_value(&session).unwrap_or_else(|_| json!({}));
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("sessionID".to_owned(), Value::String(session.id.clone()));
            }
            self.inner.bus.publish(
                event_types::SESSION_CREATED,
                Some(&session.location.directory),
                payload,
            );
        }
        Ok(session)
    }

    /// Fetches one session by ID.
    pub async fn get_session(&self, session_id: &str) -> CoreResult<SessionInfo> {
        self.inner
            .store
            .get_session(session_id)
            .await
            .map_err(map_db_err)?
            .ok_or_else(|| CoreError::SessionNotFound(session_id.to_owned()))
    }

    /// Lists sessions matching `filter`.
    pub async fn list_sessions(
        &self,
        filter: &SessionListFilter,
    ) -> CoreResult<(Vec<SessionInfo>, bool)> {
        self.inner
            .store
            .list_sessions_full(filter)
            .await
            .map_err(map_db_err)
    }

    /// Creates a new session from an imported snapshot (`POST /api/experimental/session/import`),
    /// preserving its messages and emitting `session.created`.
    pub async fn import_session(
        &self,
        info: &SessionInfo,
        messages: &[SessionMessage],
        directory_override: Option<&str>,
    ) -> CoreResult<SessionInfo> {
        let dir = directory_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&info.location.directory);
        let fallback = self.inner.config.default_directory.display().to_string();
        let create_input = SessionCreateInput {
            id: (!info.id.trim().is_empty()).then(|| info.id.clone()),
            parent_id: info.parent_id.clone(),
            location: Some(pigu_schema::api::LocationRef {
                directory: if dir.is_empty() {
                    fallback.clone()
                } else {
                    dir.to_owned()
                },
            }),
            title: info.title.clone(),
            agent: info.agent.clone(),
            model: info.model.clone(),
            permissions: info.permissions.clone(),
            metadata: info.metadata.clone(),
            ..SessionCreateInput::default()
        };
        let created = self
            .inner
            .store
            .create_session(&create_input, &fallback)
            .await
            .map_err(map_db_err)?;
        for msg in messages {
            let mut rebound = msg.clone();
            rebind_message_session_id(&mut rebound, &created.id);
            let _ = self.inner.store.append_message(&created.id, &rebound).await;
        }
        // Only emit `session.created` when the imported session has no messages; the frontend
        // marks `session.message:<id>` complete upon receiving `session.created` (assuming 0 msgs).
        if messages.is_empty() {
            let mut payload = serde_json::to_value(&created).unwrap_or_else(|_| json!({}));
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("sessionID".to_owned(), Value::String(created.id.clone()));
            }
            self.inner.bus.publish(
                event_types::SESSION_CREATED,
                Some(&created.location.directory),
                payload,
            );
        }
        Ok(created)
    }

    /// Executes a transient one-shot LLM generation against a session's current conversation
    /// history without persisting messages or mutating session state (powers `/btw`).
    pub async fn generate_transient(
        &self,
        session_id: &str,
        prompt: &str,
        extra_system: Option<&str>,
        model_override: Option<ModelRef>,
        cancel: CancellationToken,
    ) -> CoreResult<String> {
        let session = self.get_session(session_id).await?;
        let agent = session
            .agent
            .as_deref()
            .and_then(|id| self.inner.agents.get(id))
            .unwrap_or_else(|| self.inner.agents.default_agent());
        let model = model_override
            .or_else(|| session.model.clone())
            .or_else(|| agent.model.clone())
            .or_else(|| self.inner.providers.default_model())
            .ok_or_else(|| {
                CoreError::NoModelConfigured("no model configured for transient generate".into())
            })?;
        let provider = self.inner.providers.resolve_provider(&model)?;

        let context_messages = self
            .inner
            .store
            .load_session_context(&session.id)
            .await
            .map_err(map_db_err)?;
        let workspace_dir = PathBuf::from(&session.location.directory);
        let mut chat_messages = self
            .build_chat_history_for_session(&context_messages, &workspace_dir)
            .await;
        chat_messages.push(ChatMessage::User(vec![UserContentPart::Text(
            prompt.to_owned(),
        )]));

        let empty_ext = ToolExtensions::new();
        let (mut system_blocks, _) = self
            .build_system_prompts(
                &session,
                &agent,
                &resolve_effective_tool_policy(&session, self.default_tool_profile(), None),
                None,
                &empty_ext,
            )
            .await?;
        if let Some(extra) = extra_system.map(str::trim).filter(|s| !s.is_empty()) {
            system_blocks.push(extra.to_owned());
        }

        let chat_req = ChatRequest {
            model,
            system: system_blocks,
            messages: chat_messages,
            tools: Vec::new(),
            max_tokens: Some(4_096),
            temperature: agent.temperature,
            response_format: resolve_session_response_format(&session),
            cwd: PathBuf::from(&session.location.directory),
            session_id: session.id.clone(),
            native_session_id: None,
            mcp_bridge: None,
            native_context: None,
        };

        let (tx, mut rx) = mpsc::channel(64);
        let stream_task = tokio::spawn(async move { provider.stream(chat_req, tx, cancel).await });
        let mut out = String::new();
        while let Some(item) = rx.recv().await {
            match item {
                Ok(StreamChunk::TextDelta(delta)) => out.push_str(&delta),
                Ok(_) => {}
                Err(err) => return Err(CoreError::Provider(err)),
            }
        }
        let stream_res = stream_task
            .await
            .map_err(|e| CoreError::InvalidRequest(format!("generate task panicked: {e}")))?;
        stream_res?;
        Ok(out)
    }

    /// Updates mutable session attributes (`title`, `metadata`, `permissions`, `archived`).
    pub async fn update_session(
        &self,
        session_id: &str,
        patch: &SessionUpdateInput,
    ) -> CoreResult<SessionInfo> {
        let updated = self
            .inner
            .store
            .update_session(session_id, patch)
            .await
            .map_err(map_db_err)?;
        let dir = Some(updated.location.directory.as_str());
        if let Some(title) = &patch.title {
            let trimmed = title.trim();
            if trimmed.is_empty() {
                // Explicit empty title clears & regenerates from the first user prompt.
                if let Ok(ctx_msgs) = self.inner.store.load_session_context(session_id).await
                    && let Some(first_text) = ctx_msgs.iter().find_map(|m| match m {
                        SessionMessage::User { text, .. } if !text.trim().is_empty() => {
                            Some(text.trim())
                        }
                        _ => None,
                    })
                {
                    let regen: String = first_text.chars().take(60).collect();
                    let _ = self
                        .inner
                        .store
                        .update_session(
                            session_id,
                            &SessionUpdateInput {
                                title: Some(regen.clone()),
                                ..SessionUpdateInput::default()
                            },
                        )
                        .await;
                    self.inner.bus.publish(
                        event_types::SESSION_RENAMED,
                        dir,
                        json!({ "sessionID": session_id, "title": regen }),
                    );
                }
            } else {
                self.inner.bus.publish(
                    event_types::SESSION_RENAMED,
                    dir,
                    json!({ "sessionID": session_id, "title": trimmed }),
                );
            }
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
    pub async fn switch_agent(&self, session_id: &str, agent_id: &str) -> CoreResult<()> {
        if self.inner.agents.get(agent_id).is_none() {
            return Err(CoreError::AgentNotFound(agent_id.to_owned()));
        }
        let session = self.get_session(session_id).await?;
        let prev = self
            .inner
            .store
            .set_session_agent(session_id, agent_id)
            .await
            .map_err(map_db_err)?;
        let marker_id = generate_ascending_message_id();
        let marker = SessionMessage::AgentSwitched {
            id: marker_id.clone(),
            session_id: session_id.to_owned(),
            agent: agent_id.to_owned(),
            previous: prev.clone(),
            metadata: None,
            time: CreatedTime {
                created: now_millis(),
            },
        };
        let _ = self.inner.store.append_message(session_id, &marker).await;
        let event_id = marker_id.replacen("msg_", "evt_", 1);
        self.inner.bus.publish_with_id(
            event_id,
            event_types::SESSION_AGENT_SELECTED,
            Some(&session.location.directory),
            json!({ "sessionID": session_id, "agent": agent_id, "previous": prev }),
        );
        Ok(())
    }

    /// Switches the active model on a session and records a durable `model-switched` marker.
    pub async fn switch_model(&self, session_id: &str, model: &ModelRef) -> CoreResult<()> {
        let session = self.get_session(session_id).await?;
        let prev = self
            .inner
            .store
            .set_session_model(session_id, model)
            .await
            .map_err(map_db_err)?;
        let marker_id = generate_ascending_message_id();
        let marker = SessionMessage::ModelSwitched {
            id: marker_id.clone(),
            session_id: session_id.to_owned(),
            model: model.clone(),
            previous: prev.clone(),
            metadata: None,
            time: CreatedTime {
                created: now_millis(),
            },
        };
        let _ = self.inner.store.append_message(session_id, &marker).await;
        let event_id = marker_id.replacen("msg_", "evt_", 1);
        self.inner.bus.publish_with_id(
            event_id,
            event_types::SESSION_MODEL_SELECTED,
            Some(&session.location.directory),
            json!({ "sessionID": session_id, "model": model, "previous": prev }),
        );
        Ok(())
    }

    /// Moves a session to another workspace directory, persists a `location-switched` marker,
    /// and publishes `session.moved` with a matching event ID.
    pub async fn move_session(&self, session_id: &str, directory: &str) -> CoreResult<SessionInfo> {
        let previous = self.get_session(session_id).await?;
        let updated = self
            .inner
            .store
            .move_session_directory(session_id, directory)
            .await
            .map_err(map_db_err)?;
        let marker_id = generate_ascending_message_id();
        let marker = SessionMessage::LocationSwitched {
            id: marker_id.clone(),
            session_id: session_id.to_owned(),
            location: updated.location.clone(),
            project_id: Some(updated.project_id.clone()),
            subpath: updated.subpath.clone(),
            previous: Some(json!({
                "location": previous.location,
                "projectID": previous.project_id,
                "subpath": previous.subpath,
            })),
            metadata: None,
            time: CreatedTime {
                created: now_millis(),
            },
        };
        let _ = self.inner.store.append_message(session_id, &marker).await;
        let event_id = marker_id.replacen("msg_", "evt_", 1);
        self.inner.bus.publish_with_id(
            event_id,
            event_types::SESSION_MOVED,
            Some(&updated.location.directory),
            json!({
                "sessionID": session_id,
                "location": updated.location,
                "projectID": updated.project_id,
                "subpath": updated.subpath,
            }),
        );
        Ok(updated)
    }

    /// Marks the viewer's observed idle watermark.
    pub async fn mark_viewed(&self, session_id: &str, idle: i64) -> CoreResult<()> {
        let session = self.get_session(session_id).await?;
        self.inner
            .store
            .mark_session_viewed(session_id, idle)
            .await
            .map_err(map_db_err)?;
        self.inner.bus.publish(
            event_types::SESSION_VIEWED,
            Some(&session.location.directory),
            json!({ "sessionID": session_id, "idle": idle }),
        );
        Ok(())
    }

    /// Deletes a session and all descendant child sessions (interrupting and settling active drains first).
    pub async fn remove_session(&self, session_id: &str) -> CoreResult<()> {
        let session = self.get_session(session_id).await?;
        let mut tree = self
            .inner
            .store
            .list_session_tree_ids(session_id)
            .await
            .map_err(map_db_err)?;
        if tree.is_empty() {
            tree.push((session.id.clone(), session.location.directory.clone()));
        }

        // Cancel all active drains in the tree and wait briefly for teardown so trailing
        // `session.execution.interrupted` events do not arrive after `session.deleted`.
        let mut wait_receivers = Vec::new();
        if let Ok(guard) = self.inner.active.lock() {
            for (sid, _) in &tree {
                if let Some(entry) = guard.get(sid) {
                    entry.cancel.cancel();
                    wait_receivers.push(entry.done_rx.clone());
                }
            }
        }
        for mut rx in wait_receivers {
            let _ =
                tokio::time::timeout(std::time::Duration::from_secs(3), rx.wait_for(|&done| done))
                    .await;
        }

        let ids: Vec<String> = tree.iter().map(|(id, _)| id.clone()).collect();
        self.inner
            .store
            .remove_sessions(&ids)
            .await
            .map_err(map_db_err)?;
        for (sid, dir) in tree {
            self.inner.bus.publish(
                event_types::SESSION_DELETED,
                Some(&dir),
                json!({ "sessionID": sid }),
            );
        }
        Ok(())
    }

    /// Returns the IDs of all sessions currently actively draining in this process.
    pub fn active_sessions(&self) -> impl std::future::Future<Output = Vec<String>> + Send {
        let keys = self
            .inner
            .active
            .lock()
            .map(|guard| guard.keys().cloned().collect())
            .unwrap_or_default();
        std::future::ready(keys)
    }

    /// Returns whether `session_id` currently has an active drain loop in this process.
    pub fn is_active(&self, session_id: &str) -> impl std::future::Future<Output = bool> + Send {
        let active = self
            .inner
            .active
            .lock()
            .is_ok_and(|guard| guard.contains_key(session_id));
        std::future::ready(active)
    }

    /// Stages (or moves) a reversible rollback boundary at `input.message_id`, restoring workspace
    /// files captured by shadow-Git snapshots unless `input.files == Some(false)`.
    pub async fn revert_stage(
        &self,
        session_id: &str,
        input: SessionRevertStageInput,
    ) -> CoreResult<SessionRevert> {
        let session = self.get_session(session_id).await?;
        if self.is_active(session_id).await {
            return Err(CoreError::SessionBusy(session_id.to_owned()));
        }

        let next_files = self
            .inner
            .store
            .plan_revert_files(session_id, &input.message_id)
            .await
            .map_err(map_db_err)?;
        let apply_files = input.files.unwrap_or(true);

        let (original_snapshot, diff_files) = if self.inner.config.enable_shadow_git_snapshots {
            let snapshots = self.inner.snapshots.clone();
            let project_id = session.project_id.clone();
            let cwd = PathBuf::from(&session.location.directory);
            let prior_revert = session.revert.clone();
            let next_files_clone = next_files.clone();

            tokio::task::spawn_blocking(move || {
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
            .map_err(|err| CoreError::InvalidRequest(format!("snapshot task failed: {err}")))?
        } else {
            (None, Vec::new())
        };

        let revert = SessionRevert {
            message_id: input.message_id,
            part_id: None,
            snapshot: original_snapshot,
            files: Some(diff_files),
        };
        let _ = self
            .inner
            .store
            .set_session_revert(session_id, Some(&revert))
            .await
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
        let session = self.get_session(session_id).await?;
        if self.is_active(session_id).await {
            return Err(CoreError::SessionBusy(session_id.to_owned()));
        }
        let Some(revert) = session.revert else {
            return Ok(());
        };

        if self.inner.config.enable_shadow_git_snapshots
            && let Some(original) = revert.snapshot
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
            .store
            .set_session_revert(session_id, None)
            .await
            .map_err(map_db_err)?;
        self.inner.bus.publish(
            event_types::SESSION_REVERT_CLEARED,
            Some(&session.location.directory),
            json!({ "sessionID": session_id }),
        );
        if !self
            .inner
            .store
            .list_inbox(session_id)
            .await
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
        let session = self.get_session(session_id).await?;
        if self.is_active(session_id).await {
            return Err(CoreError::SessionBusy(session_id.to_owned()));
        }
        self.commit_staged_revert_inner(session_id, &session).await
    }

    async fn commit_staged_revert_inner(
        &self,
        session_id: &str,
        session: &SessionInfo,
    ) -> CoreResult<()> {
        let Some(committed) = self
            .inner
            .store
            .commit_session_revert(session_id)
            .await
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
    pub async fn fork_session(
        &self,
        source_session_id: &str,
        before: Option<&str>,
    ) -> CoreResult<SessionInfo> {
        let forked = self
            .inner
            .store
            .fork_session(source_session_id, before)
            .await
            .map_err(map_db_err)?;
        let boundary = forked.fork.as_ref().map_or_else(
            || json!({ "kind": "through", "messageID": before.unwrap_or_default() }),
            |f| serde_json::to_value(&f.boundary).unwrap_or(Value::Null),
        );
        self.inner.bus.publish(
            event_types::SESSION_FORKED,
            Some(&forked.location.directory),
            json!({
                "sessionID": forked.id,
                "parentID": source_session_id,
                "boundary": boundary,
            }),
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
        let session = self.get_session(session_id).await?;
        if !self.inner.config.enable_shadow_git_snapshots {
            return Ok((from.is_some() || to.is_some()).then(Vec::new));
        }
        let range = self
            .inner
            .store
            .resolve_turn_snapshot_range(session_id, from, to)
            .await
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
        let should_resume = input.resume;
        let item = self.admit_prompt_item(session_id, input, true).await?;
        if should_resume {
            self.wake(session_id).await;
        }
        Ok(item)
    }

    async fn admit_prompt_item(
        &self,
        session_id: &str,
        input: SessionPromptInput,
        check_active_on_revert: bool,
    ) -> CoreResult<SessionInboxItem> {
        let session = self.get_session(session_id).await?;
        if session.revert.is_some() {
            if check_active_on_revert {
                self.revert_commit(session_id).await?;
            } else {
                self.commit_staged_revert_inner(session_id, &session)
                    .await?;
            }
        }
        let materialized_files =
            materialize_prompt_attachments(self.inner.store.as_ref(), input.files).await;
        let merged_metadata = merge_prompt_metadata(
            input.metadata,
            input.reasoning_effort.as_deref(),
            input.response_format.as_ref(),
        );
        let payload = json!({
            "text": input.text,
            "files": materialized_files,
            "agents": input.agents,
            "skills": input.skills,
            "metadata": merged_metadata,
        });
        let outcome = self
            .inner
            .store
            .enqueue_inbox(session_id, input.id, "user", &payload, input.delivery)
            .await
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
        Ok(item)
    }

    /// Admits a durable user prompt into `session_inbox` BEFORE scheduling advisory execution wake.
    pub async fn prompt(&self, session_id: &str, input: SessionPromptInput) -> CoreResult<String> {
        Ok(self.prompt_item(session_id, input).await?.id)
    }

    /// Admits a user prompt and explicitly executes one complete turn in-place until every message,
    /// tool result, terminal event, and local execution slot has settled.
    ///
    /// Designed for embedded server hosts coordinating external session locks (e.g. Redis `SET NX`)
    /// and cross-Pod cancellation via [`RunTurnOptions::cancel`]:
    /// - Rejects concurrent local execution on the same `session_id` with [`CoreError::SessionBusy`]
    ///   so in-memory [`ToolExtensions`] are never silently dropped.
    /// - Safe to pair with [`EventBus::subscribe_session`] called **before** `run_turn` so zero
    ///   initial SSE frames are missed.
    /// - Returns only after durable writes and terminal lifecycle events have completed.
    pub async fn run_turn(
        &self,
        session_id: &str,
        mut input: SessionPromptInput,
        options: RunTurnOptions,
    ) -> CoreResult<RunTurnOutcome> {
        let _ = self.get_session(session_id).await?;
        if self.inner.shutting_down.load(Ordering::Relaxed) {
            return Err(CoreError::SessionBusy(session_id.to_owned()));
        }

        let cancel = options
            .cancel
            .as_ref()
            .map_or_else(CancellationToken::new, CancellationToken::child_token);
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let (done_tx, done_rx) = watch::channel(false);
        let pending_rewake = Arc::new(AtomicBool::new(false));

        {
            let mut guard = self
                .inner
                .active
                .lock()
                .map_err(|_| CoreError::Db(DbError::LockPoisoned))?;
            if guard.contains_key(session_id) {
                return Err(CoreError::SessionBusy(session_id.to_owned()));
            }
            guard.insert(
                session_id.to_owned(),
                ActiveDrain {
                    cancel: cancel.clone(),
                    shutdown_flag: Arc::clone(&shutdown_flag),
                    done_rx,
                    pending_rewake: Arc::clone(&pending_rewake),
                },
            );
        }

        let mut active_guard = ActiveDrainGuard {
            active: Arc::clone(&self.inner.active),
            session_id: session_id.to_owned(),
            done_tx: done_tx.clone(),
            armed: true,
        };

        input.resume = false;
        let item = self.admit_prompt_item(session_id, input, false).await?;
        let runtime = TurnRuntimeContext {
            extensions: options.extensions,
            allowed_tools_override: options.allowed_tools_override,
        };

        let drain = self
            .clone()
            .run_session_drain_inner(DrainLaunch {
                session_id: session_id.to_owned(),
                cancel,
                shutdown_flag,
                done_tx,
                pending_rewake,
                force_resume: false,
                runtime,
            })
            .await;
        active_guard.disarm();

        Ok(RunTurnOutcome {
            message_id: item.id,
            outcome: drain.outcome,
            suspended: drain.suspended,
            usage: drain.usage,
            cost: drain.cost,
            error: drain.error,
        })
    }

    /// Admits a durable synthetic input item into `session_inbox`, returning the durable item.
    pub async fn synthetic_item(
        &self,
        session_id: &str,
        input: SessionSyntheticInput,
    ) -> CoreResult<SessionInboxItem> {
        let session = self.get_session(session_id).await?;
        let payload = json!({
            "text": input.text,
            "description": input.description,
            "metadata": input.metadata,
        });
        let outcome = self
            .inner
            .store
            .enqueue_inbox(session_id, input.id, "synthetic", &payload, input.delivery)
            .await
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

        if input.resume && self.get_session(session_id).await?.revert.is_none() {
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
        let session = self.get_session(session_id).await?;
        if session.revert.is_some() {
            self.revert_commit(session_id).await?;
        }
        let outcome = self
            .inner
            .store
            .enqueue_inbox(
                session_id,
                input.id,
                "compaction",
                &json!({}),
                input.delivery,
            )
            .await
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
    pub async fn list_inbox(&self, session_id: &str) -> CoreResult<Vec<SessionInboxItem>> {
        self.inner
            .store
            .list_inbox(session_id)
            .await
            .map_err(map_db_err)
    }

    /// Cancels a pending inbox item before delivery.
    pub async fn cancel_inbox(&self, session_id: &str, inbox_id: &str) -> CoreResult<()> {
        let session = self.get_session(session_id).await?;
        let removed = self
            .inner
            .store
            .cancel_inbox_item(session_id, inbox_id)
            .await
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

    /// Changes delivery mode (`steer` <-> `queue`) of a pending inbox item and wakes an idle
    /// session when promoted to `steer`.
    pub async fn update_inbox_delivery(
        &self,
        session_id: &str,
        inbox_id: &str,
        delivery: InboxDelivery,
    ) -> CoreResult<()> {
        let session = self.get_session(session_id).await?;
        self.inner
            .store
            .update_inbox_delivery(session_id, inbox_id, delivery)
            .await
            .map_err(map_db_err)?;
        self.inner.bus.publish(
            event_types::SESSION_INBOX_DELIVERY_CHANGED,
            Some(&session.location.directory),
            json!({ "sessionID": session_id, "inboxID": inbox_id, "delivery": delivery }),
        );
        if delivery == InboxDelivery::Steer {
            self.wake(session_id).await;
        }
        Ok(())
    }

    /// Lists messages for `session_id` with pagination.
    pub async fn list_messages(
        &self,
        session_id: &str,
        limit: usize,
        offset: usize,
        descending: bool,
    ) -> CoreResult<(Vec<SessionMessage>, bool)> {
        self.inner
            .store
            .list_messages(session_id, limit, offset, descending)
            .await
            .map_err(map_db_err)
    }

    /// Lists messages for `session_id` with keyset cursor or offset pagination.
    pub async fn list_messages_with_cursor(
        &self,
        session_id: &str,
        limit: usize,
        offset: usize,
        descending: bool,
        anchor_message_id: Option<&str>,
        direction: Option<&str>,
    ) -> CoreResult<(Vec<SessionMessage>, bool)> {
        self.inner
            .store
            .list_messages_with_cursor(
                session_id,
                limit,
                offset,
                descending,
                anchor_message_id,
                direction,
            )
            .await
            .map_err(map_db_err)
    }

    /// Fetches one message by ID.
    pub async fn get_message(
        &self,
        session_id: &str,
        message_id: &str,
    ) -> CoreResult<SessionMessage> {
        self.inner
            .store
            .get_message(session_id, message_id)
            .await
            .map_err(map_db_err)?
            .ok_or_else(|| CoreError::MessageNotFound(message_id.to_owned()))
    }

    /// Returns the active context window (post-compaction) for `session_id`.
    pub async fn load_context(&self, session_id: &str) -> CoreResult<Vec<SessionMessage>> {
        self.inner
            .store
            .load_session_context(session_id)
            .await
            .map_err(map_db_err)
    }

    /// Schedules an advisory process-local drain for `session_id` (coalescing concurrent wakes).
    pub fn wake(&self, session_id: &str) -> impl std::future::Future<Output = ()> + Send {
        self.wake_with_resume_sync(session_id, false);
        std::future::ready(())
    }

    fn wake_with_resume_sync(&self, session_id: &str, force_resume: bool) {
        if self.inner.shutting_down.load(Ordering::Relaxed) {
            return;
        }
        let Ok(mut guard) = self.inner.active.lock() else {
            return;
        };
        if let Some(running) = guard.get(session_id) {
            running.pending_rewake.store(true, Ordering::SeqCst);
            return;
        }

        self.spawn_drain_locked(&mut guard, session_id, force_resume);
    }

    fn spawn_drain_locked(
        &self,
        guard: &mut BTreeMap<String, ActiveDrain>,
        session_id: &str,
        force_resume: bool,
    ) {
        let cancel = CancellationToken::new();
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let (done_tx, done_rx) = watch::channel(false);
        let pending_rewake = Arc::new(AtomicBool::new(false));

        guard.insert(
            session_id.to_owned(),
            ActiveDrain {
                cancel: cancel.clone(),
                shutdown_flag: Arc::clone(&shutdown_flag),
                done_rx,
                pending_rewake: Arc::clone(&pending_rewake),
            },
        );

        let engine = self.clone();
        let sid = session_id.to_owned();
        tokio::spawn(async move {
            let _ = engine
                .run_session_drain_inner(DrainLaunch {
                    session_id: sid,
                    cancel,
                    shutdown_flag,
                    done_tx,
                    pending_rewake,
                    force_resume,
                    runtime: TurnRuntimeContext::default(),
                })
                .await;
        });
    }

    /// Joins an active drain for `session_id` and resolves once it returns to idle.
    pub async fn wait(&self, session_id: &str) -> CoreResult<()> {
        let _ = self.get_session(session_id).await?;
        let done_rx = self
            .inner
            .active
            .lock()
            .ok()
            .and_then(|guard| guard.get(session_id).map(|a| a.done_rx.clone()));
        if let Some(mut rx) = done_rx {
            let _ = rx.wait_for(|&done| done).await;
        }
        Ok(())
    }

    /// Interrupts an active drain for `session_id`, returning `true` when an active run was
    /// cancelled and `false` for an idle no-op (rejects unknown sessions).
    pub async fn interrupt(&self, session_id: &str) -> CoreResult<bool> {
        self.interrupt_with_resume(session_id, false).await
    }

    /// Interrupts an active drain for `session_id`; when `resume` is `true`, schedules a fresh
    /// wake once the cancelled drain settles if steered/control inbox items are waiting.
    pub async fn interrupt_with_resume(&self, session_id: &str, resume: bool) -> CoreResult<bool> {
        let _ = self.get_session(session_id).await?;
        let active = self.inner.active.lock().ok().and_then(|guard| {
            guard
                .get(session_id)
                .map(|a| (a.cancel.clone(), a.done_rx.clone()))
        });
        let interrupted = if let Some((tok, mut done_rx)) = active {
            tok.cancel();
            if resume {
                let engine = self.clone();
                let sid = session_id.to_owned();
                tokio::spawn(async move {
                    let _ = done_rx.wait_for(|&done| done).await;
                    let has_steers = engine
                        .inner
                        .store
                        .list_inbox(&sid)
                        .await
                        .is_ok_and(|items| {
                            items.iter().any(|i| {
                                i.delivery == InboxDelivery::Steer
                                    || i.item_type == "compaction"
                                    || i.item_type == "move"
                            })
                        });
                    if has_steers {
                        engine.wake(&sid).await;
                    }
                });
            }
            true
        } else {
            if resume {
                let has_steers = self
                    .inner
                    .store
                    .list_inbox(session_id)
                    .await
                    .is_ok_and(|items| {
                        items.iter().any(|i| {
                            i.delivery == InboxDelivery::Steer
                                || i.item_type == "compaction"
                                || i.item_type == "move"
                        })
                    });
                if has_steers {
                    self.wake(session_id).await;
                }
            }
            false
        };
        Ok(interrupted)
    }

    async fn settle_crashed_assistant_message(&self, sid: &str, now: i64) {
        let Ok((messages, _)) = self.inner.store.list_messages(sid, 10, 0, true).await else {
            return;
        };
        for mut msg in messages {
            if let SessionMessage::Assistant {
                ref mut content,
                ref mut finish,
                ref mut time,
                ..
            } = msg
            {
                let mut mutated = false;
                for part in content.iter_mut() {
                    if let AssistantContent::Tool {
                        state,
                        time: tool_time,
                        ..
                    } = part
                    {
                        let pending_input = match state {
                            ToolCallState::Running { input, .. } => Some(input.clone()),
                            ToolCallState::Streaming { .. } => Some(json!({})),
                            ToolCallState::Completed { .. } | ToolCallState::Error { .. } => None,
                        };
                        if let Some(input) = pending_input {
                            *state = ToolCallState::Error {
                                input,
                                error: SessionError {
                                    error_type: "interrupted".to_owned(),
                                    message: "Tool execution interrupted by server restart"
                                        .to_owned(),
                                    status: None,
                                    response: None,
                                    retry_after_ms: None,
                                },
                                content: None,
                                metadata: None,
                                started: tool_time.as_ref().and_then(|t| t.ran),
                                completed: Some(now),
                            };
                            if let Some(t) = tool_time.as_mut() {
                                t.completed = Some(now);
                            }
                            mutated = true;
                        }
                    }
                }
                if finish.is_none() {
                    *finish = Some("interrupted".to_owned());
                    mutated = true;
                }
                if time.completed.is_none() {
                    time.completed = Some(now);
                    mutated = true;
                }
                if mutated {
                    let _ = self.inner.store.update_message(sid, &msg).await;
                }
                break;
            }
        }
    }

    /// Resumes any unfinished top-level sessions whose execution claim survived an unexpected restart,
    /// and terminalizes exhausted top-level claims and orphaned child claims.
    pub async fn recover_claimed_sessions(&self) -> Vec<String> {
        let now = now_millis();

        // 1. Terminalize top-level sessions that exceeded MAX_RECOVERY_ATTEMPTS so claims don't stay stuck.
        if let Ok(exhausted) = self
            .inner
            .store
            .list_exhausted_claimed_top_level_sessions(MAX_RECOVERY_ATTEMPTS)
            .await
        {
            for sid in exhausted {
                self.settle_crashed_assistant_message(&sid, now).await;
                let err = SessionError {
                    error_type: "recovery_exhausted".to_owned(),
                    message: "Session interrupted repeatedly across restarts; please send a follow-up prompt to continue.".to_owned(),
                    status: None,
                    response: None,
                    retry_after_ms: None,
                };
                let idle_msg = SessionMessage::Idle {
                    id: generate_ascending_message_id(),
                    session_id: sid.clone(),
                    outcome: SessionOutcome::Failed,
                    error: Some(err),
                    metadata: None,
                    time: CreatedTime { created: now },
                };
                let _ = self.inner.store.append_message(&sid, &idle_msg).await;
                let _ = self
                    .inner
                    .store
                    .release_session_execution(&sid, SessionOutcome::Failed)
                    .await;
            }
        }

        // 2. Release orphaned child session claims (parent_id IS NOT NULL) so they don't spin forever.
        if let Ok(children) = self.inner.store.list_claimed_child_sessions().await {
            for sid in children {
                self.settle_crashed_assistant_message(&sid, now).await;
                let idle_msg = SessionMessage::Idle {
                    id: generate_ascending_message_id(),
                    session_id: sid.clone(),
                    outcome: SessionOutcome::Interrupted,
                    error: None,
                    metadata: None,
                    time: CreatedTime { created: now },
                };
                let _ = self.inner.store.append_message(&sid, &idle_msg).await;
                let _ = self
                    .inner
                    .store
                    .release_session_execution(&sid, SessionOutcome::Interrupted)
                    .await;
            }
        }

        // 3. Resume recoverable top-level sessions with `force_resume = true` so already-delivered
        //    prompts actually continue instead of immediately settling as Succeeded.
        let Ok(claimed) = self
            .inner
            .store
            .list_claimed_top_level_sessions(MAX_RECOVERY_ATTEMPTS)
            .await
        else {
            return Vec::new();
        };
        for sid in &claimed {
            self.settle_crashed_assistant_message(sid, now).await;
            self.wake_with_resume_sync(sid, true);
        }
        claimed
    }

    /// Gracefully shuts down active drains, preserving write-ahead execution claims for next startup.
    pub async fn shutdown(&self) {
        self.inner.shutting_down.store(true, Ordering::SeqCst);
        let drains: Vec<(CancellationToken, Arc<AtomicBool>)> = self
            .inner
            .active
            .lock()
            .map(|guard| {
                guard
                    .values()
                    .map(|a| (a.cancel.clone(), Arc::clone(&a.shutdown_flag)))
                    .collect()
            })
            .unwrap_or_default();
        for (cancel, flag) in drains {
            flag.store(true, Ordering::SeqCst);
            cancel.cancel();
        }
        self.inner.sdk_tools.shutdown().await;
        self.inner.tools.mcp().shutdown_all().await;
    }

    /// Executes a direct user shell command (`POST /api/session/{id}/shell`), emits
    /// `session.shell.started` and `session.shell.ended` SSE events, and records it in history.
    pub async fn run_direct_shell(
        &self,
        session_id: &str,
        id: Option<String>,
        command: String,
    ) -> CoreResult<SessionMessage> {
        let session = self.get_session(session_id).await?;
        let dir = Some(session.location.directory.as_str());
        let msg_id = id.unwrap_or_else(generate_ascending_message_id);
        let shell_id = format!("shl_{}", Uuid::new_v4().simple());
        let started_at = now_millis();
        let event_id = msg_id.replacen("msg_", "evt_", 1);

        self.inner.bus.publish_with_id(
            event_id,
            event_types::SESSION_SHELL_STARTED,
            dir,
            json!({
                "sessionID": session_id,
                "shell": {
                    "id": shell_id,
                    "command": command,
                    "status": "running",
                    "exit": null,
                    "metadata": {},
                }
            }),
        );

        // Direct `!command` invocations are explicitly submitted by the user in the composer,
        // so bypass LLM tool permission prompts (otherwise `!ls` hangs waiting for approval).
        let mut ctx = self.build_tool_context(
            &session,
            None,
            Arc::new(ToolExtensions::new()),
            CancellationToken::new(),
        );
        ctx.permission_checker = None;
        let output = self
            .inner
            .tools
            .execute("shell", json!({ "command": command }), &ctx)
            .await?;
        let exit_code = output
            .metadata
            .as_ref()
            .and_then(|m| m.get("exit").or_else(|| m.get("exitCode")))
            .and_then(Value::as_i64)
            .and_then(|c| i32::try_from(c).ok());
        let output_text = output.as_combined_text();
        let output_len = output_text.len();
        let output_obj = json!({
            "output": output_text,
            "cursor": output_len,
            "size": output_len,
            "truncated": false,
        });
        let completed_at = now_millis();
        let status = "exited";
        let msg = SessionMessage::Shell {
            id: msg_id,
            session_id: session_id.to_owned(),
            shell_id: Some(shell_id.clone()),
            command: command.clone(),
            status: Some(status.to_owned()),
            output: output_obj.clone(),
            exit_code,
            metadata: None,
            time: ShellTime {
                created: started_at,
                completed: Some(completed_at),
            },
        };
        self.inner
            .store
            .append_message(session_id, &msg)
            .await
            .map_err(map_db_err)?;
        self.inner.bus.publish(
            event_types::SESSION_SHELL_ENDED,
            dir,
            json!({
                "sessionID": session_id,
                "shell": {
                    "id": shell_id,
                    "command": command,
                    "status": status,
                    "exit": exit_code,
                    "metadata": {},
                },
                "output": output_obj,
            }),
        );
        Ok(msg)
    }

    async fn run_session_drain_inner(self, launch: DrainLaunch) -> DrainOutcome {
        let DrainLaunch {
            session_id,
            cancel,
            shutdown_flag,
            done_tx,
            pending_rewake,
            mut force_resume,
            runtime,
        } = launch;
        let drain_span = info_span!("pigu.session.drain", session_id = %session_id);
        async move {
            let Ok(initial_session) = self.get_session(&session_id).await else {
                self.finish_coordinator_entry(&session_id, &done_tx, &pending_rewake)
                    .await;
                return DrainOutcome {
                    outcome: SessionOutcome::Failed,
                    suspended: false,
                    usage: TokenUsage::default(),
                    cost: 0.0,
                    error: Some(SessionError {
                        error_type: "not_found".to_owned(),
                        message: format!("session not found: {session_id}"),
                        status: Some(404),
                        response: None,
                        retry_after_ms: None,
                    }),
                };
            };
            let dir = initial_session.location.directory.clone();

            if let Err(err) = self.inner.store.claim_session_execution(&session_id).await {
                warn!(session_id = %session_id, error = %err, "failed to claim session execution");
                let core_err = map_db_err(err);
                self.finish_coordinator_entry(&session_id, &done_tx, &pending_rewake)
                    .await;
                return DrainOutcome {
                    outcome: SessionOutcome::Failed,
                    suspended: false,
                    usage: TokenUsage::default(),
                    cost: 0.0,
                    error: Some(core_error_to_session_error(&core_err)),
                };
            }
            self.inner.bus.publish(
                event_types::SESSION_EXECUTION_STARTED,
                Some(&dir),
                json!({ "sessionID": session_id }),
            );

            let mut steps_used: u32 = 0;
            let mut continue_after_tools = false;
            let mut mid_stream_continuations: u32 = 0;
            let mut wrapup_step_pending = false;
            let mut final_outcome = SessionOutcome::Succeeded;
            let mut turn_suspended = false;
            let mut final_error: Option<SessionError> = None;
            let mut turn_usage = TokenUsage::default();
            let mut turn_cost = 0.0_f64;

            loop {
                if cancel.is_cancelled() {
                    final_outcome = SessionOutcome::Interrupted;
                    break;
                }

                let Ok(session) = self.get_session(&session_id).await else {
                    break;
                };
                let agent = session
                    .agent
                    .as_deref()
                    .and_then(|id| self.inner.agents.get(id))
                    .unwrap_or_else(|| self.inner.agents.default_agent());
                let max_steps = agent.steps.unwrap_or(DEFAULT_MAX_STEPS);

                // 1. Promote durable inbox items according to Session Core delivery rules.
                let inbox = self
                    .inner
                    .store
                    .list_inbox(&session_id)
                    .await
                    .unwrap_or_default();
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
                        .store
                        .deliver_inbox_item(&session_id, &item.id, None)
                        .await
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
                            if matches!(
                                err,
                                CoreError::Provider(pigu_providers::ProviderError::Cancelled)
                            ) || cancel.is_cancelled()
                            {
                                final_outcome = SessionOutcome::Interrupted;
                            } else {
                                final_outcome = SessionOutcome::Failed;
                                final_error = Some(core_error_to_session_error(&err));
                            }
                            break;
                        }
                        ran_control_only = true;
                    }
                }
                if final_outcome != SessionOutcome::Succeeded {
                    break;
                }

                // Priority B: other steered user / synthetic inputs in enqueue order, stopping before the first steered `move`.
                let steered_inputs: Vec<SessionInboxItem> = inbox
                    .iter()
                    .filter(|item| item.delivery == InboxDelivery::Steer)
                    .take_while(|item| item.item_type != "move")
                    .filter(|item| matches!(item.item_type.as_str(), "user" | "synthetic"))
                    .cloned()
                    .collect();
                for item in steered_inputs {
                    if let Some(msg) = inbox_item_to_message(&item)
                        && self
                            .inner
                            .store
                            .deliver_inbox_item(&session_id, &item.id, Some(&msg))
                            .await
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

                // Handle any steered `move` control item once preceding steers have delivered.
                if !promoted_user_input
                    && let Some(move_item) = inbox.iter().find(|item| {
                        item.delivery == InboxDelivery::Steer && item.item_type == "move"
                    })
                    && self
                        .inner
                        .store
                        .deliver_inbox_item(&session_id, &move_item.id, None)
                        .await
                        .unwrap_or(false)
                {
                    self.inner.bus.publish(
                        event_types::SESSION_INBOX_DELIVERED,
                        Some(&session.location.directory),
                        json!({ "sessionID": session_id, "inboxID": move_item.id }),
                    );
                    if let Some(target_dir) = move_item
                        .payload
                        .get("directory")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                    {
                        let _ = self.move_session(&session_id, target_dir).await;
                    }
                    ran_control_only = true;
                }

                // Priority C: at idle boundary (not mid-tool-chain and no steers), deliver AT MOST ONE queued item.
                if !promoted_user_input && !ran_control_only && !continue_after_tools {
                    if let Some(queued) = inbox.iter().find(|i| i.delivery == InboxDelivery::Queue)
                    {
                        if queued.item_type == "compaction" {
                            if self
                                .inner
                                .store
                                .deliver_inbox_item(&session_id, &queued.id, None)
                                .await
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
                                    if matches!(
                                        err,
                                        CoreError::Provider(
                                            pigu_providers::ProviderError::Cancelled
                                        )
                                    ) || cancel.is_cancelled()
                                    {
                                        final_outcome = SessionOutcome::Interrupted;
                                    } else {
                                        final_outcome = SessionOutcome::Failed;
                                        final_error = Some(core_error_to_session_error(&err));
                                    }
                                    break;
                                }
                                continue;
                            }
                        } else if queued.item_type == "move" {
                            if self
                                .inner
                                .store
                                .deliver_inbox_item(&session_id, &queued.id, None)
                                .await
                                .unwrap_or(false)
                            {
                                self.inner.bus.publish(
                                    event_types::SESSION_INBOX_DELIVERED,
                                    Some(&session.location.directory),
                                    json!({ "sessionID": session_id, "inboxID": queued.id }),
                                );
                                if let Some(target_dir) = queued
                                    .payload
                                    .get("directory")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.trim().is_empty())
                                {
                                    let _ = self.move_session(&session_id, target_dir).await;
                                }
                                continue;
                            }
                        } else if let Some(msg) = inbox_item_to_message(queued)
                            && self
                                .inner
                                .store
                                .deliver_inbox_item(&session_id, &queued.id, Some(&msg))
                                .await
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
                    wrapup_step_pending = false;
                    turn_usage = TokenUsage::default();
                    turn_cost = 0.0;
                    // Auto-populate session title from first prompt for top-level sessions only.
                    if session.parent_id.is_none()
                        && session.title.is_none()
                        && let Ok(ctx_msgs) =
                            self.inner.store.load_session_context(&session_id).await
                        && let Some(first_text) = ctx_msgs.iter().find_map(|m| match m {
                            SessionMessage::User { text, .. } if !text.trim().is_empty() => {
                                Some(text.trim())
                            }
                            _ => None,
                        })
                    {
                        let title: String = first_text.chars().take(60).collect();
                        let _ = self
                            .update_session(
                                &session_id,
                                &SessionUpdateInput {
                                    title: Some(title),
                                    ..SessionUpdateInput::default()
                                },
                            )
                            .await;
                    }
                }

                let resuming_recovered = std::mem::take(&mut force_resume);
                if !promoted_user_input && !continue_after_tools && !resuming_recovered {
                    if (ran_control_only || pending_rewake.swap(false, Ordering::SeqCst))
                        && self
                            .inner
                            .store
                            .list_inbox(&session_id)
                            .await
                            .is_ok_and(|items| !items.is_empty())
                    {
                        continue;
                    }
                    break;
                }
                let suppress_tools = if steps_used >= max_steps {
                    if wrapup_step_pending {
                        debug!(session_id = %session_id, max_steps, "step allowance reached after wrap-up");
                        break;
                    }
                    // Inject one final no-tool wrap-up prompt so the user gets a clean summary
                    // instead of an abrupt silent stop at the step budget boundary.
                    wrapup_step_pending = true;
                    let wrapup_text = "You have reached the maximum step limit for this turn. Do not call any more tools; provide a concise final summary of what you completed and any remaining next steps.";
                    let synthetic_id = generate_ascending_message_id();
                    let synthetic_msg = SessionMessage::Synthetic {
                        id: synthetic_id.clone(),
                        session_id: session_id.clone(),
                        text: wrapup_text.to_owned(),
                        description: Some("Step limit reached — final summary".to_owned()),
                        metadata: None,
                        time: CreatedTime {
                            created: now_millis(),
                        },
                    };
                    let _ = self
                        .inner
                        .store
                        .append_message(&session_id, &synthetic_msg)
                        .await;
                    self.inner.bus.publish_with_id(
                        synthetic_id.replacen("msg_", "evt_", 1),
                        event_types::SESSION_SYNTHETIC,
                        Some(&session.location.directory),
                        json!({
                            "sessionID": session_id,
                            "text": wrapup_text,
                            "description": "Step limit reached — final summary",
                        }),
                    );
                    true
                } else {
                    false
                };

                // 2. Execute ONE explicit LLM step from reloaded session history.
                steps_used += 1;
                let allow_mid_stream_continue =
                    !suppress_tools && mid_stream_continuations < MAX_MID_STREAM_CONTINUATIONS;
                match Box::pin(self.execute_single_step(
                    &session,
                    &agent,
                    StepExecutionParams {
                        step_index: steps_used,
                        allow_mid_stream_continue,
                        suppress_tools,
                        runtime: &runtime,
                    },
                    cancel.clone(),
                ))
                .await
                {
                    Ok((StepOutcome::ContinueWithToolResults, step_usage, step_cost)) => {
                        turn_usage.add_assign(step_usage);
                        turn_cost += step_cost;
                        continue_after_tools = !suppress_tools;
                        mid_stream_continuations = 0;
                    }
                    Ok((StepOutcome::ContinueAfterIncompleteStream, step_usage, step_cost)) => {
                        turn_usage.add_assign(step_usage);
                        turn_cost += step_cost;
                        mid_stream_continuations += 1;
                        continue_after_tools = true;
                    }
                    Ok((StepOutcome::Suspended, step_usage, step_cost)) => {
                        turn_usage.add_assign(step_usage);
                        turn_cost += step_cost;
                        turn_suspended = true;
                        break;
                    }
                    Ok((StepOutcome::Done, step_usage, step_cost)) => {
                        turn_usage.add_assign(step_usage);
                        turn_cost += step_cost;
                        continue_after_tools = false;
                        mid_stream_continuations = 0;
                        if suppress_tools {
                            break;
                        }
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
                    json!({
                        "sessionID": session_id,
                        "reason": "shutdown",
                        "tokens": turn_usage,
                        "cost": turn_cost,
                    }),
                );
            } else {
                let idle_id = generate_ascending_message_id();
                let idle_evt_id = idle_id.replacen("msg_", "evt_", 1);
                let idle_msg = SessionMessage::Idle {
                    id: idle_id,
                    session_id: session_id.clone(),
                    outcome: final_outcome,
                    error: final_error.clone(),
                    metadata: turn_suspended.then(|| json!({ "suspended": true })),
                    time: CreatedTime {
                        created: now_millis(),
                    },
                };
                let _ = self.inner.store.append_message(&session_id, &idle_msg).await;
                let _ = self
                    .inner
                    .store
                    .release_session_execution(&session_id, final_outcome)
                    .await;

                match final_outcome {
                    SessionOutcome::Succeeded => {
                        self.inner.bus.publish_with_id(
                            idle_evt_id,
                            event_types::SESSION_EXECUTION_SUCCEEDED,
                            Some(&dir),
                            json!({
                                "sessionID": session_id,
                                "suspended": turn_suspended,
                                "tokens": turn_usage,
                                "cost": turn_cost,
                            }),
                        );
                    }
                    SessionOutcome::Failed => {
                        self.inner.bus.publish_with_id(
                            idle_evt_id,
                            event_types::SESSION_EXECUTION_FAILED,
                            Some(&dir),
                            json!({
                                "sessionID": session_id,
                                "error": final_error,
                                "tokens": turn_usage,
                                "cost": turn_cost,
                            }),
                        );
                    }
                    SessionOutcome::Interrupted => {
                        self.inner.bus.publish_with_id(
                            idle_evt_id,
                            event_types::SESSION_EXECUTION_INTERRUPTED,
                            Some(&dir),
                            json!({
                                "sessionID": session_id,
                                "reason": "user",
                                "tokens": turn_usage,
                                "cost": turn_cost,
                            }),
                        );
                    }
                }
            }

            self.finish_coordinator_entry(&session_id, &done_tx, &pending_rewake)
                .await;

            DrainOutcome {
                outcome: final_outcome,
                suspended: turn_suspended,
                usage: turn_usage,
                cost: turn_cost,
                error: final_error,
            }
        }
        .instrument(drain_span)
        .await
    }

    async fn finish_coordinator_entry(
        &self,
        session_id: &str,
        done_tx: &watch::Sender<bool>,
        pending_rewake: &Arc<AtomicBool>,
    ) {
        if let Ok(mut guard) = self.inner.active.lock() {
            guard.remove(session_id);
        }
        let _ = done_tx.send(true);
        // Honor any wake() that arrived during drain teardown (after the loop exited but before
        // `active` was released) so follow-up / post-Stop prompts are never stranded in inbox.
        if pending_rewake.swap(false, Ordering::SeqCst)
            && !self.inner.shutting_down.load(Ordering::SeqCst)
            && self
                .inner
                .store
                .list_inbox(session_id)
                .await
                .is_ok_and(|items| !items.is_empty())
        {
            self.wake(session_id).await;
        }
    }

    async fn execute_single_step(
        &self,
        session: &SessionInfo,
        agent: &pigu_schema::provider::AgentInfo,
        params: StepExecutionParams<'_>,
        cancel: CancellationToken,
    ) -> CoreResult<(StepOutcome, TokenUsage, f64)> {
        let StepExecutionParams {
            step_index,
            allow_mid_stream_continue,
            suppress_tools,
            runtime,
        } = params;
        let mut model = session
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
        let effective_ns = self.effective_namespace_for(session);
        let step_span = info_span!(
            "pigu.session.step",
            session_id = %session.id,
            namespace = ?effective_ns,
            agent = %agent.id,
            model = %format!("{}/{}", model.provider_id, model.id),
            step_index
        );
        async move {
        let tool_policy = resolve_effective_tool_policy(
            session,
            self.default_tool_profile(),
            runtime.allowed_tools_override.as_deref(),
        );
        if tool_policy.profile != ToolProfile::Full && is_native_cli_model(&model) {
            return Err(CoreError::InvalidRequest(format!(
                "native CLI model `{}/{}` is blocked under toolProfile `{}`; select a cloud model or use toolProfile `full`",
                model.provider_id,
                model.id,
                tool_policy.profile.as_str()
            )));
        }

        let mut context_messages = self
            .inner
            .store
            .load_session_context(&session.id)
            .await
            .map_err(map_db_err)?;
        let turn_metadata = extract_latest_user_metadata(&context_messages);
        if let Some(turn_effort) = extract_latest_user_reasoning_effort(&context_messages) {
            model.variant = Some(turn_effort);
        }
        let response_format = extract_latest_user_response_format(&context_messages)
            .or_else(|| resolve_session_response_format(session));

        let provider = self.inner.providers.resolve_provider(&model)?;
        let resolved_model_info = self
            .inner
            .providers
            .get_provider(&model.provider_id)
            .and_then(|p| p.models.get(&model.id).cloned());

        let (system_blocks, native_context) = self
            .build_system_prompts(
                session,
                agent,
                &tool_policy,
                turn_metadata.as_ref(),
                &runtime.extensions,
            )
            .await?;

        let workspace_dir = PathBuf::from(&session.location.directory);
        let mut chat_messages = self
            .build_chat_history_for_session(&context_messages, &workspace_dir)
            .await;

        // Proactive auto-compaction for cloud models when estimated context approaches model window.
        if !is_native_cli_model(&model)
            && let Some(ref minfo) = resolved_model_info
            && minfo.limit.context >= 8_192
        {
            let usable = minfo
                .limit
                .context
                .saturating_sub(minfo.limit.output.min(minfo.limit.context / 2));
            let threshold = usable.saturating_mul(85) / 100;
            let estimated = estimate_chat_tokens(&chat_messages, &system_blocks);
            if estimated > threshold && chat_messages.len() > 4 {
                debug!(
                    session_id = %session.id,
                    estimated,
                    threshold,
                    context_limit = minfo.limit.context,
                    "triggering automatic context compaction before step"
                );
                if self
                    .run_compaction(session, None, "auto", cancel.clone())
                    .await
                    .is_ok()
                {
                    context_messages = self
                        .inner
                        .store
                        .load_session_context(&session.id)
                        .await
                        .map_err(map_db_err)?;
                    chat_messages = self
                        .build_chat_history_for_session(&context_messages, &workspace_dir)
                        .await;
                } else if cancel.is_cancelled() {
                    return Err(CoreError::Provider(
                        pigu_providers::ProviderError::Cancelled,
                    ));
                }
            }
        }

        let tool_ctx = self.build_tool_context(
            session,
            turn_metadata.clone(),
            Arc::clone(&runtime.extensions),
            cancel.clone(),
        );
        let collab_mode = resolve_collaboration_mode(session);
        let (enable_subagent, enable_swarm) = collab_mode.tool_flags();
        let mcp_tool_names: HashSet<String> = self
            .inner
            .tools
            .mcp()
            .export_tools()
            .await
            .into_iter()
            .map(|t| t.name().to_owned())
            .collect();
        let tool_defs: Vec<_> = if suppress_tools {
            Vec::new()
        } else {
            self.inner
                .tools
                .definitions_for(&tool_ctx)
                .await
                .into_iter()
                .filter(|def| {
                    if matches!(
                        def.name.as_str(),
                        "subagent" | "subagent_create" | "subagent_list"
                    ) && !enable_subagent
                    {
                        return false;
                    }
                    if matches!(
                        def.name.as_str(),
                        "swarm_manage" | "swarm_post" | "swarm_task"
                    ) && !enable_swarm
                    {
                        return false;
                    }
                    let is_sdk = self.inner.tools.is_sdk_tool(&def.name);
                    let is_mcp = mcp_tool_names.contains(&def.name);
                    let is_host = self.inner.tools.is_host_tool(&def.name);
                    tool_policy.permits(&def.name, is_sdk, is_mcp, is_host)
                })
                .collect()
        };

        let native_source = ExternalSourceApp::from_model_ref(&model.provider_id, &model.id);
        let native_session_id = if let Some(target_engine) = native_source {
            let resolved = resolve_native_session_id(session, target_engine);
            // If this session previously had an upstream CLI thread for a different engine,
            // detach it (preserving ownership in `ownedNativeSessions`) so the new CLI starts a
            // clean thread initialized from Pigu's JSONL context handoff.
            if resolved.is_none() && has_attached_native_session(session) {
                self.detach_native_session_id(&session.id).await;
            }
            resolved
        } else {
            // Switching to a Cloud API turn introduces turns that any prior upstream CLI thread
            // has never seen; detach the old CLI thread so switching back later uses the JSONL
            // handoff containing these Cloud turns.
            if has_attached_native_session(session) {
                self.detach_native_session_id(&session.id).await;
            }
            None
        };

        // When executing through a local native CLI engine (Codex, Claude, Antigravity, OpenCode,
        // DSH, etc.), acquire an ephemeral loopback Streamable-HTTP MCP Bridge lease so the CLI
        // can invoke Pigu's SubAgent (`subagent`, `subagent_create`, `subagent_list`), Team/Swarm
        // (`swarm_manage`, `swarm_post`, `swarm_task`), and workbench tools via natural language.
        let mut _mcp_lease = None;
        let mcp_bridge_cfg = if is_native_cli_model(&model) {
            let instructions =
                build_collaboration_instructions(collab_mode, &session.location.directory);
            let bridge_instructions = if instructions.is_empty() {
                "Pigu Workbench Built-in MCP: use memory_save / memory_list / memory_delete for cross-session memory, render_html for inline interactive HTML/SVG charts & visual widgets, sandbox_preview for live HTML/React/SVG UI preview, and browser_* tools when available. Embed local or generated images inline in Markdown with `![caption](path)`.".to_owned()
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

        let step_start_snapshot = if self.inner.config.enable_shadow_git_snapshots {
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
        } else {
            None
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
        self.inner
            .store
            .append_message(&session.id, &assistant_msg)
            .await
            .map_err(map_db_err)?;

        self.inner.bus.publish(
            event_types::SESSION_STEP_STARTED,
            dir,
            json!({
                "sessionID": session.id,
                "assistantMessageID": assistant_msg_id,
                "agent": agent.id,
                "model": model,
                "snapshot": step_start_snapshot,
                "started": step_started,
            }),
        );

        let resolved_max_tokens = resolved_model_info
            .as_ref()
            .and_then(|m| u32::try_from(m.limit.output).ok())
            .filter(|&n| n > 0)
            .map(|n| n.clamp(1_024, 65_536));

        let mut chat_req = ChatRequest {
            model: model.clone(),
            system: system_blocks,
            messages: chat_messages,
            tools: tool_defs,
            max_tokens: resolved_max_tokens,
            temperature: agent.temperature,
            response_format,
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
        let mut reasoning_native: Option<Value> = None;
        let mut reasoning_started = false;
        let mut reasoning_started_at = step_started;
        let mut reasoning_ordinal: usize = 0;
        let mut streamed_blocks: Vec<AssistantContent> = Vec::new();
        let mut native_tool_indices: BTreeMap<String, usize> = BTreeMap::new();
        let mut pending_tools: Vec<(String, String, Value)> = Vec::new();
        let mut usage = TokenUsage::default();
        let mut finish_reason = "stop".to_owned();
        let mut persisted_native_sid: Option<String> = None;

        let mut attempt: u32 = 0;
        let mut timeout_attempts: u32 = 0;
        let mut announced_retry = false;
        let mut retried_context_overflow = false;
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
            let stream_span = info_span!(
                "pigu.provider.stream",
                session_id = %session.id,
                model = %format!("{}/{}", model.provider_id, model.id),
                attempt
            );
            let stream_task = tokio::spawn(
                async move {
                    prov_attempt
                        .stream(req_attempt, chunk_tx, cancel_stream)
                        .await
                }
                .instrument(stream_span),
            );

            let mut step_err: Option<pigu_providers::ProviderError> = None;

            while let Some(item) = chunk_rx.recv().await {
                match item {
                    Ok(StreamChunk::TextDelta(delta)) => {
                        if reasoning_started {
                            let ended_at = now_millis();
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
                            if !reasoning_acc.is_empty() || reasoning_native.is_some() {
                                streamed_blocks.push(AssistantContent::Reasoning {
                                    text: std::mem::take(&mut reasoning_acc),
                                    native: reasoning_native.take(),
                                    time: Some(ReasoningTime {
                                        created: reasoning_started_at,
                                        completed: Some(ended_at),
                                    }),
                                    created: Some(reasoning_started_at),
                                    completed: Some(ended_at),
                                });
                            }
                            reasoning_started = false;
                            reasoning_ordinal += 1;
                        }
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
                        if text_started {
                            let ended_at = now_millis();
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
                                    completed: Some(ended_at),
                                });
                            }
                            text_started = false;
                            text_ordinal += 1;
                        }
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
                    Ok(StreamChunk::ReasoningMetadata(meta)) => {
                        merge_reasoning_metadata(&mut reasoning_native, &meta);
                    }
                    Ok(StreamChunk::ToolCall {
                        id,
                        name,
                        arguments,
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
                            if !reasoning_acc.is_empty() || reasoning_native.is_some() {
                                streamed_blocks.push(AssistantContent::Reasoning {
                                    text: std::mem::take(&mut reasoning_acc),
                                    native: reasoning_native.take(),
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
                            if !reasoning_acc.is_empty() || reasoning_native.is_some() {
                                streamed_blocks.push(AssistantContent::Reasoning {
                                    text: std::mem::take(&mut reasoning_acc),
                                    native: reasoning_native.take(),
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

                        let has_output = !output.is_empty();
                        let content_parts = vec![ToolOutputContent::Text { text: output }];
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
                            let mut fail_payload = json!({
                                "sessionID": session.id,
                                "assistantMessageID": assistant_msg_id,
                                "id": id,
                                "error": structured,
                                "metadata": meta_obj,
                                "executed": true,
                                "native": native_meta,
                            });
                            if has_output && let Some(obj) = fail_payload.as_object_mut() {
                                obj.insert(
                                    "content".to_owned(),
                                    serde_json::to_value(&content_parts).unwrap_or(Value::Null),
                                );
                            }
                            self.inner.bus.publish(
                                event_types::SESSION_TOOL_FAILED,
                                dir,
                                fail_payload,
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
                                    content: has_output.then_some(content_parts),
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
                        let trimmed = nsid.trim();
                        if !trimmed.is_empty() && persisted_native_sid.as_deref() != Some(trimmed) {
                            self.persist_native_session_id(&session.id, native_source, trimmed)
                                .await;
                            persisted_native_sid = Some(trimmed.to_owned());
                        }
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

            // Emergency context-overflow recovery: run auto-compaction once and retry cleanly.
            if no_output_emitted
                && !retried_context_overflow
                && !is_native_cli_model(&model)
                && !cancel.is_cancelled()
                && is_context_overflow_error(&err)
            {
                retried_context_overflow = true;
                warn!(
                    session_id = %session.id,
                    error = %err,
                    "provider reported context overflow; running emergency compaction and retrying step"
                );
                if self
                    .run_compaction(session, None, "auto", cancel.clone())
                    .await
                    .is_ok()
                    && let Ok(reloaded_ctx) =
                        self.inner.store.load_session_context(&session.id).await
                {
                    let ws_reload = PathBuf::from(&session.location.directory);
                    chat_req.messages = self
                        .build_chat_history_for_session(&reloaded_ctx, &ws_reload)
                        .await;
                    attempt = 0;
                    continue;
                } else if cancel.is_cancelled() {
                    return Err(CoreError::Provider(
                        pigu_providers::ProviderError::Cancelled,
                    ));
                }
            }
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
                            let _ = self
                                .inner
                                .store
                                .update_message(&session.id, &assistant_msg)
                                .await;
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
                let mid_err = err.to_session_error();
                self.settle_running_native_tools(
                    &session.id,
                    dir,
                    &assistant_msg_id,
                    &mut partial_blocks,
                    &mid_err,
                    interrupted_at,
                );
                if !reasoning_acc.is_empty() || reasoning_native.is_some() {
                    partial_blocks.push(AssistantContent::Reasoning {
                        text: reasoning_acc,
                        native: reasoning_native.take(),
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
                self.inner
                    .store
                    .update_message(&session.id, &assistant_msg)
                    .await
                    .map_err(map_db_err)?;
                self.inner.bus.publish(
                    event_types::SESSION_STEP_STREAMED,
                    dir,
                    json!({
                        "sessionID": session.id,
                        "assistantMessageID": assistant_msg_id,
                    }),
                );
                if usage.total() > 0
                    && let Ok((total_cost, total_tokens)) = self
                        .inner
                        .store
                        .record_session_usage(&session.id, 0.0, usage)
                        .await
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

                // Publish retry countdown BEFORE `session.step.ended` while `assistant_msg_id` is
                // still active so the UI displays the banner during the sleep and clears it cleanly
                // once the step closes (or is cancelled).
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
                let wait_cancelled = tokio::select! {
                    () = cancel.cancelled() => true,
                    () = tokio::time::sleep(delay) => false,
                };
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
                if wait_cancelled {
                    return Err(CoreError::Provider(
                        pigu_providers::ProviderError::Cancelled,
                    ));
                }

                let synthetic_id = generate_ascending_message_id();
                let synthetic_msg = SessionMessage::Synthetic {
                    id: synthetic_id.clone(),
                    session_id: session.id.clone(),
                    text: CONTINUE_AFTER_INCOMPLETE_STREAM.to_owned(),
                    description: Some("Continue after interrupted stream".to_owned()),
                    metadata: None,
                    time: CreatedTime {
                        created: now_millis(),
                    },
                };
                self.inner
                    .store
                    .append_message(&session.id, &synthetic_msg)
                    .await
                    .map_err(map_db_err)?;
                self.inner.bus.publish_with_id(
                    synthetic_id.replacen("msg_", "evt_", 1),
                    event_types::SESSION_SYNTHETIC,
                    dir,
                    json!({
                        "sessionID": session.id,
                        "text": CONTINUE_AFTER_INCOMPLETE_STREAM,
                        "description": "Continue after interrupted stream",
                    }),
                );
                return Ok((StepOutcome::ContinueAfterIncompleteStream, usage, 0.0));
            }

            let structured = err.to_session_error();

            // Preserve any partial text/reasoning/tool cards already streamed before surfacing terminal failure.
            if reasoning_started || text_started || !streamed_blocks.is_empty() {
                let failed_at = now_millis();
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
                self.settle_running_native_tools(
                    &session.id,
                    dir,
                    &assistant_msg_id,
                    &mut partial_blocks,
                    &structured,
                    failed_at,
                );
                if !reasoning_acc.is_empty() || reasoning_native.is_some() {
                    partial_blocks.push(AssistantContent::Reasoning {
                        text: reasoning_acc,
                        native: reasoning_native.take(),
                        time: Some(ReasoningTime {
                            created: reasoning_started_at,
                            completed: Some(failed_at),
                        }),
                        created: Some(reasoning_started_at),
                        completed: Some(failed_at),
                    });
                }
                if !text_acc.is_empty() {
                    partial_blocks.push(AssistantContent::Text {
                        text: text_acc,
                        native: None,
                        created: Some(text_started_at),
                        completed: Some(failed_at),
                    });
                }
                if let SessionMessage::Assistant { content, .. } = &mut assistant_msg {
                    *content = partial_blocks;
                }
            }

            finalize_failed_assistant_message(&mut assistant_msg, structured.clone());
            self.finalize_step_snapshot(
                session,
                step_start_snapshot.as_deref(),
                &mut assistant_msg,
            )
            .await;
            let _ = self
                .inner
                .store
                .update_message(&session.id, &assistant_msg)
                .await;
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
                let settled_content = vec![ToolOutputContent::Text {
                    text: String::new(),
                }];
                self.inner.bus.publish(
                    event_types::SESSION_TOOL_SUCCESS,
                    dir,
                    json!({
                        "sessionID": session.id,
                        "assistantMessageID": assistant_msg_id,
                        "id": id,
                        "content": settled_content,
                        "metadata": settled_meta,
                        "executed": true,
                        "native": native,
                    }),
                );
                *state = ToolCallState::Completed {
                    input: settled_input,
                    content: settled_content,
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
        if !reasoning_acc.is_empty() || reasoning_native.is_some() {
            content_blocks.push(AssistantContent::Reasoning {
                text: reasoning_acc,
                native: reasoning_native.take(),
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
        self.inner
            .store
            .update_message(&session.id, &assistant_msg)
            .await
            .map_err(map_db_err)?;
        self.inner.bus.publish(
            event_types::SESSION_STEP_STREAMED,
            dir,
            json!({
                "sessionID": session.id,
                "assistantMessageID": assistant_msg_id,
            }),
        );

        // Execute each requested tool and settle its state durably, honoring cancellation and
        // stateless turn suspension (`ToolOutput.suspend_turn`) immediately.
        let had_tools = !pending_tools.is_empty();
        let mut suspended_by_tool = false;
        for (offset, (cid, cname, cargs)) in pending_tools.into_iter().enumerate() {
            let tool_started = now_millis();
            if suspended_by_tool {
                let skipped_err = SessionError {
                    error_type: "suspended".to_owned(),
                    message: "Skipped because an earlier tool suspended the turn for confirmation"
                        .to_owned(),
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
                        "id": cid,
                        "error": skipped_err,
                        "metadata": {},
                        "executed": false,
                    }),
                );
                if let SessionMessage::Assistant { content, .. } = &mut assistant_msg
                    && let Some(AssistantContent::Tool { state, time, .. }) =
                        content.get_mut(tool_start_idx + offset)
                {
                    *state = ToolCallState::Error {
                        input: cargs,
                        error: skipped_err,
                        content: None,
                        metadata: None,
                        started: None,
                        completed: None,
                    };
                    *time = Some(ToolTime {
                        created: tool_started,
                        ran: None,
                        completed: Some(tool_started),
                    });
                }
                self.inner
                    .store
                    .update_message(&session.id, &assistant_msg)
                    .await
                    .map_err(map_db_err)?;
                continue;
            }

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

            let is_sdk = self.inner.tools.is_sdk_tool(&cname);
            let is_mcp = mcp_tool_names.contains(&cname);
            let is_host = self.inner.tools.is_host_tool(&cname);
            let tool_span = info_span!(
                "pigu.tool.execute",
                session_id = %session.id,
                tool_name = %cname,
                tool_call_id = %cid
            );
            let exec_res = if cancel.is_cancelled() {
                Err(pigu_tools::ToolError::Cancelled)
            } else if tool_policy.permits(&cname, is_sdk, is_mcp, is_host) {
                tokio::select! {
                    () = cancel.cancelled() => Err(pigu_tools::ToolError::Cancelled),
                    res = self
                        .inner
                        .tools
                        .execute(&cname, cargs.clone(), &tool_ctx)
                        .instrument(tool_span) => res,
                }
            } else {
                Err(pigu_tools::ToolError::PermissionDenied(format!(
                    "tool `{cname}` is disabled by session security policy (toolProfile=`{}`)",
                    tool_policy.profile.as_str()
                )))
            };
            let tool_done = now_millis();

            let settled_state = match exec_res {
                Ok(out) => {
                    if out.suspend_turn {
                        suspended_by_tool = true;
                    }
                    self.inner.bus.publish(
                        event_types::SESSION_TOOL_SUCCESS,
                        dir,
                        json!({
                            "sessionID": session.id,
                            "assistantMessageID": assistant_msg_id,
                            "id": cid,
                            "content": out.content,
                            "metadata": out.metadata,
                            "suspendTurn": out.suspend_turn,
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
                            "metadata": {},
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
            self.inner
                .store
                .update_message(&session.id, &assistant_msg)
                .await
                .map_err(map_db_err)?;
        }

        let cancelled_during_tools = cancel.is_cancelled();
        let completed_at = now_millis();
        self.finalize_step_snapshot(session, step_start_snapshot.as_deref(), &mut assistant_msg)
            .await;
        let (step_end_snapshot, step_end_files) = match &assistant_msg {
            SessionMessage::Assistant {
                snapshot: Some(val),
                ..
            } => (
                val.get("end")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                val.get("files").cloned(),
            ),
            _ => (None, None),
        };
        let step_cost = resolved_model_info
            .as_ref()
            .map_or(0.0, |m| compute_usage_cost(&m.cost, &usage));
        let final_finish = if cancelled_during_tools {
            "interrupted".to_owned()
        } else if suspended_by_tool {
            "suspended".to_owned()
        } else if had_tools {
            "tool-calls".to_owned()
        } else {
            finish_reason.clone()
        };
        if let SessionMessage::Assistant {
            finish, time, cost, ..
        } = &mut assistant_msg
        {
            *finish = Some(final_finish.clone());
            *cost = step_cost;
            time.completed = Some(completed_at);
        }
        self.inner
            .store
            .update_message(&session.id, &assistant_msg)
            .await
            .map_err(map_db_err)?;

        if let Ok((total_cost, total_tokens)) = self
            .inner
            .store
            .record_session_usage(&session.id, step_cost, usage)
            .await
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

        let mut step_ended_payload = json!({
            "sessionID": session.id,
            "assistantMessageID": assistant_msg_id,
            "finish": final_finish,
            "suspended": suspended_by_tool,
            "cost": step_cost,
            "tokens": usage,
        });
        if let Some(obj) = step_ended_payload.as_object_mut() {
            if let Some(end_snap) = step_end_snapshot {
                obj.insert("snapshot".to_owned(), Value::String(end_snap));
            }
            if let Some(files) = step_end_files
                && !files.is_null()
            {
                obj.insert("files".to_owned(), files);
            }
        }
        self.inner
            .bus
            .publish(event_types::SESSION_STEP_ENDED, dir, step_ended_payload);

        if cancelled_during_tools {
            return Err(CoreError::Provider(
                pigu_providers::ProviderError::Cancelled,
            ));
        }

        if suspended_by_tool {
            Ok((StepOutcome::Suspended, usage, step_cost))
        } else if had_tools {
            Ok((StepOutcome::ContinueWithToolResults, usage, step_cost))
        } else if finish_reason == "length" && allow_mid_stream_continue {
            let synthetic_id = generate_ascending_message_id();
            let synthetic_msg = SessionMessage::Synthetic {
                id: synthetic_id.clone(),
                session_id: session.id.clone(),
                text: CONTINUE_AFTER_INCOMPLETE_STREAM.to_owned(),
                description: Some("Continue after max output length".to_owned()),
                metadata: None,
                time: CreatedTime {
                    created: now_millis(),
                },
            };
            self.inner
                .store
                .append_message(&session.id, &synthetic_msg)
                .await
                .map_err(map_db_err)?;
            self.inner.bus.publish_with_id(
                synthetic_id.replacen("msg_", "evt_", 1),
                event_types::SESSION_SYNTHETIC,
                dir,
                json!({
                    "sessionID": session.id,
                    "text": CONTINUE_AFTER_INCOMPLETE_STREAM,
                    "description": "Continue after max output length",
                }),
            );
            Ok((StepOutcome::ContinueAfterIncompleteStream, usage, step_cost))
        } else {
            Ok((StepOutcome::Done, usage, step_cost))
        }
        }
        .instrument(step_span)
        .await
    }

    fn settle_running_native_tools(
        &self,
        session_id: &str,
        dir: Option<&str>,
        assistant_msg_id: &str,
        blocks: &mut [AssistantContent],
        error: &SessionError,
        now: i64,
    ) {
        for block in blocks {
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
                    event_types::SESSION_TOOL_FAILED,
                    dir,
                    json!({
                        "sessionID": session_id,
                        "assistantMessageID": assistant_msg_id,
                        "id": id,
                        "error": error,
                        "metadata": settled_meta,
                        "executed": true,
                        "native": native,
                    }),
                );
                *state = ToolCallState::Error {
                    input: settled_input,
                    error: error.clone(),
                    content: None,
                    metadata: Some(settled_meta),
                    started: started_ts,
                    completed: Some(now),
                };
                if let Some(t) = time.as_mut() {
                    t.completed = Some(now);
                }
            }
        }
    }

    async fn detach_native_session_id(&self, session_id: &str) {
        let Ok(Some(current)) = self.inner.store.get_session(session_id).await else {
            return;
        };
        let mut meta = current.metadata.unwrap_or_else(|| json!({}));
        let Some(obj) = meta.as_object_mut() else {
            return;
        };
        let prev_source = obj
            .remove("nativeSessionSource")
            .and_then(|v| v.as_str().and_then(ExternalSourceApp::from_slug));
        if let Some(prev_nsid) = obj
            .remove("nativeSessionID")
            .and_then(|v| v.as_str().map(str::to_owned))
        {
            record_owned_native_session(obj, prev_source, &prev_nsid);
        }
        obj.insert("nativeSessionDetached".to_owned(), Value::Bool(true));
        let _ = self
            .inner
            .store
            .update_session(
                session_id,
                &SessionUpdateInput {
                    metadata: Some(meta),
                    ..SessionUpdateInput::default()
                },
            )
            .await;
    }

    async fn record_ephemeral_native_session_ownership(
        &self,
        session_id: &str,
        source: Option<ExternalSourceApp>,
        nsid: &str,
    ) {
        let trimmed = nsid.trim();
        if trimmed.is_empty() {
            return;
        }
        let Ok(Some(current)) = self.inner.store.get_session(session_id).await else {
            return;
        };
        let mut meta = current.metadata.unwrap_or_else(|| json!({}));
        let Some(obj) = meta.as_object_mut() else {
            return;
        };
        record_owned_native_session(obj, source, trimmed);
        let _ = self
            .inner
            .store
            .update_session(
                session_id,
                &SessionUpdateInput {
                    metadata: Some(meta),
                    ..SessionUpdateInput::default()
                },
            )
            .await;
        let owned_ids = owned_external_ids_for_native_session(session_id, None, source, trimmed);
        if let Ok(pruned) = self
            .inner
            .store
            .prune_owned_external_duplicate_sessions(&owned_ids, &HashSet::new())
            .await
        {
            for (dup_id, dup_dir) in pruned {
                self.inner.bus.publish(
                    event_types::SESSION_DELETED,
                    Some(&dup_dir),
                    json!({ "sessionID": dup_id }),
                );
            }
        }
    }

    async fn persist_native_session_id(
        &self,
        session_id: &str,
        source: Option<ExternalSourceApp>,
        nsid: &str,
    ) {
        let trimmed = nsid.trim();
        if trimmed.is_empty() {
            return;
        }
        let Ok(Some(current)) = self.inner.store.get_session(session_id).await else {
            return;
        };
        let mut meta = current.metadata.unwrap_or_else(|| json!({}));
        let Some(obj) = meta.as_object_mut() else {
            return;
        };
        let own_external_id = session_id
            .starts_with("ses_ext_")
            .then(|| {
                obj.get("externalID")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
            })
            .flatten();

        // Preserve any previous nativeSessionID (e.g. from v1.2.x before `ownedNativeSessions`
        // existed, or before switching engines) so older child CLI rollouts remain owned.
        if let Some(prev_nsid) = obj
            .get("nativeSessionID")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != trimmed)
            .map(ToOwned::to_owned)
        {
            let prev_source = obj
                .get("nativeSessionSource")
                .and_then(Value::as_str)
                .and_then(ExternalSourceApp::from_slug);
            record_owned_native_session(obj, prev_source, &prev_nsid);
        }

        obj.insert(
            "nativeSessionID".to_owned(),
            Value::String(trimmed.to_owned()),
        );
        if let Some(src) = source {
            obj.insert(
                "nativeSessionSource".to_owned(),
                Value::String(src.as_str().to_owned()),
            );
        } else {
            obj.remove("nativeSessionSource");
        }
        record_owned_native_session(obj, source, trimmed);

        if let Err(err) = self
            .inner
            .store
            .update_session(
                session_id,
                &SessionUpdateInput {
                    metadata: Some(meta),
                    ..SessionUpdateInput::default()
                },
            )
            .await
        {
            warn!(
                session_id = %session_id,
                error = %err,
                "failed to persist nativeSessionID"
            );
            return;
        }

        let owned_ids = owned_external_ids_for_native_session(
            session_id,
            own_external_id.as_deref(),
            source,
            trimmed,
        );
        if owned_ids.is_empty() {
            return;
        }
        match self
            .inner
            .store
            .prune_owned_external_duplicate_sessions(&owned_ids, &HashSet::new())
            .await
        {
            Ok(pruned) => {
                for (dup_id, dup_dir) in pruned {
                    self.inner.bus.publish(
                        event_types::SESSION_DELETED,
                        Some(&dup_dir),
                        json!({ "sessionID": dup_id }),
                    );
                }
            }
            Err(err) => {
                warn!(
                    session_id = %session_id,
                    error = %err,
                    "failed to prune duplicate external session"
                );
            }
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

        let context = self
            .inner
            .store
            .load_session_context(&session.id)
            .await
            .map_err(map_db_err)?;
        let model = self.resolve_effective_model(session).ok_or_else(|| {
            CoreError::NoModelConfigured("no model available for context compaction".to_owned())
        })?;

        // Delegate to vendor-native compaction first for supported native CLI engines
        // (Antigravity `/compact`, Claude Code `/compact`, Codex `thread/compact/start`).
        if let Some((native_engine, binary_path)) =
            self.inner.providers.resolve_native_engine(&model)
            && let Some(native_sid) = resolve_native_session_id(session, native_engine)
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
                &native_sid,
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
                    self.inner
                        .store
                        .append_message(&session.id, &compaction_msg)
                        .await
                        .map_err(map_db_err)?;
                    if usage.total() > 0 {
                        let _ = self
                            .inner
                            .store
                            .record_session_usage(&session.id, 0.0, usage)
                            .await;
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
                    let structured = compaction_error_to_session_error(&err);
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
        let compact_native_source =
            ExternalSourceApp::from_model_ref(&model.provider_id, &model.id);

        let workspace_dir = PathBuf::from(&session.location.directory);
        let mut messages = self
            .build_chat_history_for_session(&context, &workspace_dir)
            .await;
        messages.push(ChatMessage::User(vec![UserContentPart::Text(
            concat!(
                "Produce a concise, high-signal technical handoff summary of our conversation so far using this exact structure so future steps can continue seamlessly:\n\n",
                "## Goal\nState the user's primary objective and constraints.\n\n",
                "## Accomplished\nList completed work, verified results, and current state.\n\n",
                "## Key Files\nList important file paths, symbols, commands, and URLs.\n\n",
                "## Decisions & Constraints\nCapture important architectural choices, user preferences, and pitfalls to avoid.\n\n",
                "## Next Steps\nList the immediate remaining work in priority order."
            )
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
            response_format: None,
            cwd: PathBuf::from(&session.location.directory),
            session_id: session.id.clone(),
            native_session_id: None,
            mcp_bridge: None,
            native_context: is_native_cli_model(&model).then(|| NativeCliContext {
                plan_mode: true,
                ..NativeCliContext::default()
            }),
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
                Ok(StreamChunk::NativeSessionId(nsid)) => {
                    self.record_ephemeral_native_session_ownership(
                        &session.id,
                        compact_native_source,
                        &nsid,
                    )
                    .await;
                }
                Ok(StreamChunk::Usage(u)) => usage = u,
                Ok(_) => {}
                Err(err) => {
                    let structured = compaction_error_to_session_error(&err);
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
            let structured = compaction_error_to_session_error(&err);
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
        self.inner
            .store
            .append_message(&session.id, &compaction_msg)
            .await
            .map_err(map_db_err)?;
        // Detach any old uncompacted upstream native CLI thread so subsequent native CLI turns
        // launch fresh with the compacted handoff summary instead of resuming stale pre-compaction state.
        if has_attached_native_session(session) {
            self.detach_native_session_id(&session.id).await;
        }
        let _ = self
            .inner
            .store
            .record_session_usage(&session.id, 0.0, usage)
            .await;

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
        tool_policy: &EffectiveToolPolicy,
        turn_metadata: Option<&Value>,
        extensions: &ToolExtensions,
    ) -> CoreResult<(Vec<String>, NativeCliContext)> {
        let mut blocks = Vec::new();
        let mut native_custom_sections = Vec::new();
        if let Some(prompt) = &agent.prompt
            && !prompt.trim().is_empty()
        {
            blocks.push(prompt.clone());
            if !agent.native {
                native_custom_sections.push(prompt.trim().to_owned());
            }
        }
        if let Some(custom_system) = session
            .metadata
            .as_ref()
            .and_then(|m| m.get("systemPrompt").or_else(|| m.get("system")))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            blocks.push(custom_system.to_owned());
            native_custom_sections.push(custom_system.to_owned());
        }

        if let Some(injector) = &self.inner.context_injector {
            let injected = injector
                .inject(&ContextInjectRequest {
                    session,
                    agent_id: &agent.id,
                    turn_metadata,
                    extensions,
                })
                .await?;
            for block in injected {
                let trimmed = block.trim();
                if !trimmed.is_empty() {
                    blocks.push(block.clone());
                    native_custom_sections.push(trimmed.to_owned());
                }
            }
        }

        if tool_policy.profile != ToolProfile::None && self.inner.tools.has_builtin("render_html") {
            blocks.push(
                "<inline_visuals>\n- To present interactive visual explanations, charts, diagrams, calculators, dashboards, or UI prototypes directly in the conversation, call `render_html` (preferred: keeps raw HTML out of future context) or emit a fenced ```pigu-widget / ```svg / ```html block.\n- To display local or generated images inline in your reply, reference them with standard Markdown `![caption](path)` (workspace-relative or absolute path).\n</inline_visuals>".to_owned(),
            );
        }

        if tool_policy.profile == ToolProfile::Full && self.inner.config.enable_local_fs_discovery {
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

            // Inject live Swarm roster, worktrees, tasks, and recent board messages when inside a Swarm.
            if let Some(swarm_block) =
                load_dynamic_swarm_prompt_block(&self.inner.config.memory_data_dir, session)
            {
                blocks.push(swarm_block);
            }

            // Inject available skills catalog so cloud models know installed workspace/global/P3 skills.
            let ws_for_skills = PathBuf::from(&session.location.directory);
            let skill_cfg = self.inner.skill_config.clone();
            if let Ok(Ok(skills)) =
                tokio::task::spawn_blocking(move || discover_skills(&ws_for_skills, &skill_cfg))
                    .await
                && !skills.is_empty()
            {
                let lines: Vec<String> = skills
                    .iter()
                    .take(40)
                    .map(|s| {
                        let desc = s.description.as_deref().map_or("", str::trim);
                        if desc.is_empty() {
                            format!("- `{}` ({})", s.id, s.name)
                        } else {
                            format!("- `{}`: {desc}", s.id)
                        }
                    })
                    .collect();
                blocks.push(format!(
                    "<available_skills>\nUse the `skill` tool to load full instructions whenever a task matches one of these installed skills:\n{}\n</available_skills>",
                    lines.join("\n")
                ));
            }
        }

        // Inject enabled long-term Visual Memories (strictly scoped to session namespace when present).
        let mut memories_block = None;
        if self.inner.config.enable_local_memory_store {
            let effective_ns = self.effective_namespace_for(session);
            let store = self.inner.memory.resolve_store(effective_ns.as_deref());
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
        }

        let combined_native_memories = match (native_custom_sections.is_empty(), memories_block) {
            (true, mem) => mem,
            (false, None) => Some(format!(
                "# Custom System Instructions\n{}",
                native_custom_sections.join("\n\n")
            )),
            (false, Some(mem)) => Some(format!(
                "# Custom System Instructions\n{}\n\n{mem}",
                native_custom_sections.join("\n\n")
            )),
        };

        let native_context = NativeCliContext {
            plan_mode: agent.id.eq_ignore_ascii_case("plan"),
            memories: combined_native_memories,
            ide_context: None,
        };

        Ok((blocks, native_context))
    }

    async fn finalize_step_snapshot(
        &self,
        session: &SessionInfo,
        start_tree: Option<&str>,
        assistant_msg: &mut SessionMessage,
    ) {
        if !self.inner.config.enable_shadow_git_snapshots {
            return;
        }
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

    fn effective_namespace_for(&self, session: &SessionInfo) -> Option<String> {
        session
            .namespace
            .as_deref()
            .and_then(MemoryStore::sanitize_namespace)
            .or_else(|| {
                session
                    .metadata
                    .as_ref()
                    .and_then(|m| m.get("namespace"))
                    .and_then(Value::as_str)
                    .and_then(MemoryStore::sanitize_namespace)
            })
            .or_else(|| self.default_namespace())
    }

    fn build_tool_context(
        &self,
        session: &SessionInfo,
        turn_metadata: Option<Value>,
        extensions: Arc<ToolExtensions>,
        cancel: CancellationToken,
    ) -> ToolContext {
        let effective_ns = self.effective_namespace_for(session);
        ToolContext {
            session_id: session.id.clone(),
            project_id: session.project_id.clone(),
            cwd: PathBuf::from(&session.location.directory),
            is_top_level_session: is_top_level_session(session),
            home_dir: self.inner.config.home_dir.clone(),
            memory: self.inner.memory.resolve_store(effective_ns.as_deref()),
            skill_config: self.inner.skill_config.clone(),
            todos: self.inner.todos.clone(),
            http_client: self.inner.providers.http_client().clone(),
            permission_checker: Some(Arc::new(self.inner.permissions.clone())),
            form_prompter: Some(Arc::new(self.inner.forms.clone())),
            session_metadata: session.metadata.clone(),
            turn_metadata,
            extensions,
            cancel,
        }
    }

    async fn build_chat_history_for_session(
        &self,
        messages: &[SessionMessage],
        workspace_dir: &Path,
    ) -> Vec<ChatMessage> {
        let blobs = prefetch_media_blobs(self.inner.store.as_ref(), messages).await;
        let enable_local_fs = self.inner.config.enable_local_fs_discovery;
        let max_tool_chars = self.inner.config.max_tool_result_chars;
        if !enable_local_fs {
            return build_chat_history(
                messages,
                workspace_dir,
                &self.inner.skill_config,
                &blobs,
                false,
                max_tool_chars,
            );
        }
        let owned_msgs = messages.to_vec();
        let ws = workspace_dir.to_path_buf();
        let skill_cfg = self.inner.skill_config.clone();
        tokio::task::spawn_blocking(move || {
            build_chat_history(&owned_msgs, &ws, &skill_cfg, &blobs, true, max_tool_chars)
        })
        .await
        .unwrap_or_default()
    }
}

/// Resolved per-session tool exposure and execution security policy.
struct EffectiveToolPolicy {
    server_ceiling: ToolProfile,
    profile: ToolProfile,
    allowed_tools: Option<HashSet<String>>,
    disabled_tools: HashSet<String>,
}

impl EffectiveToolPolicy {
    fn is_host_privileged_tool(name: &str) -> bool {
        matches!(
            name,
            "bash"
                | "read"
                | "write"
                | "edit"
                | "glob"
                | "grep"
                | "list"
                | "skill"
                | "sandbox_preview"
                | "subagent"
                | "subagent_create"
                | "subagent_list"
                | "swarm_manage"
                | "swarm_post"
                | "swarm_task"
        )
    }

    fn is_chat_safe_builtin(name: &str) -> bool {
        matches!(
            name,
            "memory_list"
                | "memory_save"
                | "memory_delete"
                | "websearch"
                | "webfetch"
                | "todowrite"
                | "todo"
                | "question"
                | "render_html"
        )
    }

    fn permits(
        &self,
        name: &str,
        is_sdk_tool: bool,
        is_mcp_tool: bool,
        is_host_tool: bool,
    ) -> bool {
        if self.disabled_tools.contains(name) {
            return false;
        }
        // Server ceiling is immutable: when server runs in `chat` or `none`, host-privileged tools
        // can never be re-enabled by per-session `allowedTools` or per-turn overrides.
        if self.server_ceiling != ToolProfile::Full && Self::is_host_privileged_tool(name) {
            return false;
        }
        if let Some(ref allow) = self.allowed_tools {
            return allow.contains(name);
        }
        match self.profile {
            ToolProfile::Full => true,
            ToolProfile::Chat => {
                is_sdk_tool || is_mcp_tool || is_host_tool || Self::is_chat_safe_builtin(name)
            }
            ToolProfile::None => false,
        }
    }
}

fn resolve_effective_tool_policy(
    session: &SessionInfo,
    server_ceiling: ToolProfile,
    allowed_tools_override: Option<&[String]>,
) -> EffectiveToolPolicy {
    let requested = session
        .metadata
        .as_ref()
        .and_then(|m| m.get("piguToolProfile").or_else(|| m.get("toolProfile")))
        .and_then(Value::as_str)
        .and_then(ToolProfile::parse_str)
        .unwrap_or(ToolProfile::Full);
    let profile = server_ceiling.restrict_with(requested);
    let allowed_tools = if let Some(override_list) = allowed_tools_override {
        Some(
            override_list
                .iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect::<HashSet<String>>(),
        )
    } else {
        session
            .metadata
            .as_ref()
            .and_then(|m| m.get("piguAllowedTools").or_else(|| m.get("allowedTools")))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect::<HashSet<String>>()
            })
    };
    let disabled_tools = session
        .metadata
        .as_ref()
        .and_then(|m| {
            m.get("piguDisabledTools")
                .or_else(|| m.get("disabledTools"))
        })
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect::<HashSet<String>>()
        })
        .unwrap_or_default();

    EffectiveToolPolicy {
        server_ceiling,
        profile,
        allowed_tools,
        disabled_tools,
    }
}

fn extract_latest_user_metadata(messages: &[SessionMessage]) -> Option<Value> {
    messages.iter().rev().find_map(|m| match m {
        SessionMessage::User { metadata, .. } => metadata.clone(),
        _ => None,
    })
}

fn merge_prompt_metadata(
    existing: Option<Value>,
    reasoning_effort: Option<&str>,
    response_format: Option<&ResponseFormat>,
) -> Option<Value> {
    let clean_effort = reasoning_effort
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    if clean_effort.is_none() && response_format.is_none() {
        return existing;
    }
    let mut map = match existing {
        Some(Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    };
    if let Some(effort) = clean_effort {
        map.insert("reasoningEffort".to_owned(), Value::String(effort));
    }
    if let Some(fmt) = response_format
        && let Ok(val) = serde_json::to_value(fmt)
    {
        map.insert("responseFormat".to_owned(), val);
    }
    Some(Value::Object(map))
}

fn compaction_error_to_session_error(err: &pigu_providers::ProviderError) -> SessionError {
    let mut structured = err.to_session_error();
    if matches!(err, pigu_providers::ProviderError::Cancelled) {
        "aborted".clone_into(&mut structured.error_type);
    }
    structured
}

fn extract_latest_user_reasoning_effort(messages: &[SessionMessage]) -> Option<String> {
    let latest_user = messages
        .iter()
        .rev()
        .find(|m| matches!(m, SessionMessage::User { .. }))?;
    match latest_user {
        SessionMessage::User { metadata, .. } => metadata
            .as_ref()
            .and_then(|meta| {
                meta.get("reasoningEffort")
                    .or_else(|| meta.get("variant"))
                    .and_then(Value::as_str)
            })
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        _ => None,
    }
}

fn extract_latest_user_response_format(messages: &[SessionMessage]) -> Option<ResponseFormat> {
    let latest_user = messages
        .iter()
        .rev()
        .find(|m| matches!(m, SessionMessage::User { .. }))?;
    match latest_user {
        SessionMessage::User { metadata, .. } => metadata
            .as_ref()
            .and_then(|meta| meta.get("responseFormat"))
            .and_then(|val| serde_json::from_value::<ResponseFormat>(val.clone()).ok()),
        _ => None,
    }
}

fn resolve_session_response_format(session: &SessionInfo) -> Option<ResponseFormat> {
    session
        .metadata
        .as_ref()
        .and_then(|m| {
            m.get("piguResponseFormat")
                .or_else(|| m.get("responseFormat"))
        })
        .and_then(|val| serde_json::from_value::<ResponseFormat>(val.clone()).ok())
}

fn has_attached_native_session(session: &SessionInfo) -> bool {
    let Some(meta) = session.metadata.as_ref() else {
        return false;
    };
    if meta
        .get("nativeSessionID")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return true;
    }
    meta.get("nativeSessionDetached").and_then(Value::as_bool) != Some(true)
        && meta
            .get("externalID")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
}

fn resolve_native_session_id(
    session: &SessionInfo,
    target_engine: ExternalSourceApp,
) -> Option<String> {
    let meta = session.metadata.as_ref()?;
    if let Some(nsid) = meta
        .get("nativeSessionID")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let recorded_source = meta
            .get("nativeSessionSource")
            .and_then(Value::as_str)
            .and_then(ExternalSourceApp::from_slug);
        if let Some(src) = recorded_source {
            return (src == target_engine).then(|| nsid.to_owned());
        }
        // Legacy v1.2.x row without `nativeSessionSource`: reject obvious cross-engine conflicts
        // against imported external session source.
        let external_source = meta
            .get("source")
            .or_else(|| meta.get("externalSource"))
            .and_then(Value::as_str)
            .and_then(ExternalSourceApp::from_slug)
            .or_else(|| ExternalSourceApp::from_session_id(&session.id));
        if external_source.is_some_and(|src| src != target_engine) {
            return None;
        }
        return Some(nsid.to_owned());
    }
    if meta.get("nativeSessionDetached").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let ext_source = meta
        .get("source")
        .or_else(|| meta.get("externalSource"))
        .and_then(Value::as_str)
        .and_then(ExternalSourceApp::from_slug)
        .or_else(|| ExternalSourceApp::from_session_id(&session.id));
    if ext_source != Some(target_engine) {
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
    Suspended,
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

fn parse_generic_data_uri(raw: &str) -> Option<(String, String)> {
    let rest = raw.trim().strip_prefix("data:")?;
    let (header, data) = rest.split_once(',')?;
    let mime = header
        .split(';')
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("application/octet-stream")
        .to_owned();
    if header.to_ascii_lowercase().contains(";base64") {
        let cleaned: String = data.chars().filter(|c| !c.is_whitespace()).collect();
        if !cleaned.is_empty() {
            return Some((mime, cleaned));
        }
    }
    None
}

async fn materialize_prompt_attachments(
    store: &dyn SessionStore,
    files: Vec<PromptFileAttachment>,
) -> Vec<PromptFileAttachment> {
    if !store.supports_blobs() {
        return files;
    }
    let mut out = Vec::with_capacity(files.len());
    for mut file in files {
        let candidate = if let (Some(mime), Some(data)) =
            (file.mime.as_deref(), file.data.as_deref())
            && !data.trim().is_empty()
        {
            Some((mime.to_owned(), data.trim().to_owned()))
        } else {
            parse_generic_data_uri(&file.uri)
        };
        if let Some((mime, b64)) = candidate
            && let Ok(bytes) = BASE64.decode(b64.as_bytes())
            && !bytes.is_empty()
        {
            let mut hasher = Sha256::new();
            hasher.update(&bytes);
            let hash = hex::encode(hasher.finalize());
            let _ = store
                .put_blob(&hash, &mime, &bytes, file.width, file.height)
                .await;
            if file.bytes.is_none() {
                file.bytes = u64::try_from(bytes.len()).ok();
            }
            if file.uri.trim().is_empty() || file.uri.trim().starts_with("data:") {
                file.uri = format!("media:{hash}");
                file.data = None;
            }
            if file.mime.is_none() {
                file.mime = Some(mime);
            }
        }
        out.push(file);
    }
    out
}

async fn prefetch_media_blobs(
    store: &dyn SessionStore,
    messages: &[SessionMessage],
) -> HashMap<String, (String, Vec<u8>)> {
    let mut blobs = HashMap::new();
    for msg in messages {
        if let SessionMessage::User { files, .. } = msg {
            for file in files {
                if let Some(hash) = file.uri.trim().strip_prefix("media:") {
                    let clean = hash.trim();
                    if !clean.is_empty()
                        && !blobs.contains_key(clean)
                        && let Ok(Some(pair)) = store.get_blob(clean).await
                    {
                        blobs.insert(clean.to_owned(), pair);
                    }
                }
            }
        }
    }
    blobs
}

fn infer_file_media_mime(path: &Path) -> Option<(&'static str, bool)> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)?;
    match ext.as_str() {
        "png" => Some(("image/png", true)),
        "jpg" | "jpeg" => Some(("image/jpeg", true)),
        "webp" => Some(("image/webp", true)),
        "gif" => Some(("image/gif", true)),
        "pdf" => Some(("application/pdf", false)),
        "mp3" => Some(("audio/mpeg", false)),
        "wav" => Some(("audio/wav", false)),
        "m4a" => Some(("audio/mp4", false)),
        "ogg" => Some(("audio/ogg", false)),
        "mp4" => Some(("video/mp4", false)),
        "webm" => Some(("video/webm", false)),
        _ => None,
    }
}

fn resolve_attached_file_part(
    file: &PromptFileAttachment,
    workspace_dir: &Path,
    blobs: &HashMap<String, (String, Vec<u8>)>,
    allow_local_fs: bool,
) -> UserContentPart {
    const MAX_INLINE_LINES: usize = 400;
    const MAX_INLINE_BYTES: usize = 32_768;
    const MAX_MEDIA_BYTES: usize = 15 * 1024 * 1024;

    // 1. Inline base64 payload (image or PDF/audio/video/text).
    if let (Some(mime), Some(data)) = (file.mime.as_deref(), file.data.as_deref())
        && !data.trim().is_empty()
    {
        if mime.starts_with("image/") {
            return UserContentPart::ImageBase64 {
                mime: mime.to_owned(),
                data: data.trim().to_owned(),
            };
        }
        if mime == "application/pdf" || mime.starts_with("audio/") || mime.starts_with("video/") {
            return UserContentPart::FileBase64 {
                mime: mime.to_owned(),
                data: data.trim().to_owned(),
                name: file.name.clone(),
            };
        }
        if mime.starts_with("text/")
            && let Ok(bytes) = BASE64.decode(data.trim().as_bytes())
        {
            let text = String::from_utf8_lossy(&bytes);
            let label = file.name.as_deref().unwrap_or("attachment");
            return UserContentPart::Text(format!(
                "<attached_file name=\"{label}\">\n{text}\n</attached_file>"
            ));
        }
    }

    // 2. `data:<mime>;base64,...` URI.
    if let Some((mime, data)) = parse_image_data_uri(&file.uri) {
        return UserContentPart::ImageBase64 { mime, data };
    }
    if let Some((mime, data)) = parse_generic_data_uri(&file.uri) {
        if mime == "application/pdf" || mime.starts_with("audio/") || mime.starts_with("video/") {
            return UserContentPart::FileBase64 {
                mime,
                data,
                name: file.name.clone(),
            };
        }
        if mime.starts_with("text/")
            && let Ok(bytes) = BASE64.decode(data.as_bytes())
        {
            let text = String::from_utf8_lossy(&bytes);
            let label = file.name.as_deref().unwrap_or("attachment");
            return UserContentPart::Text(format!(
                "<attached_file name=\"{label}\">\n{text}\n</attached_file>"
            ));
        }
    }

    // 3. Content-addressed `media:<sha256>` hydrated from prefetched store blobs.
    if let Some(hash) = file.uri.trim().strip_prefix("media:")
        && let Some((mime, bytes)) = blobs.get(hash.trim())
    {
        if mime.starts_with("image/") {
            return UserContentPart::ImageBase64 {
                mime: mime.clone(),
                data: BASE64.encode(bytes),
            };
        }
        if mime == "application/pdf" || mime.starts_with("audio/") || mime.starts_with("video/") {
            return UserContentPart::FileBase64 {
                mime: mime.clone(),
                data: BASE64.encode(bytes),
                name: file.name.clone(),
            };
        }
        if mime.starts_with("text/") {
            let text = String::from_utf8_lossy(bytes);
            let label = file.name.as_deref().unwrap_or(hash);
            return UserContentPart::Text(format!(
                "<attached_file name=\"{label}\">\n{text}\n</attached_file>"
            ));
        }
    }

    let candidate_uri = if file.uri.trim().is_empty() {
        file.source
            .as_ref()
            .and_then(|s| s.get("uri"))
            .and_then(Value::as_str)
            .unwrap_or_default()
    } else {
        file.uri.as_str()
    };

    // 4. `file://` or workspace path (`@file`, `@folder`, or `file://` image/PDF/audio/video).
    // Strictly disabled in multi-tenant embedded server mode (`!allow_local_fs`) to prevent
    // arbitrary container filesystem disclosure via crafted attachment URIs.
    if allow_local_fs && let Some((path, lines)) = parse_file_uri_and_lines(candidate_uri) {
        let display_path = path
            .strip_prefix(workspace_dir)
            .ok()
            .map(|rel| rel.to_string_lossy().replace('\\', "/"))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        let abs_path = if path.is_absolute() {
            path.clone()
        } else {
            workspace_dir.join(&path)
        };

        if abs_path.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&abs_path) {
                let mut names: Vec<String> = entries
                    .flatten()
                    .map(|e| {
                        let mut name = e.file_name().to_string_lossy().into_owned();
                        if e.file_type().is_ok_and(|ft| ft.is_dir()) {
                            name.push('/');
                        }
                        name
                    })
                    .collect();
                names.sort();
                let total = names.len();
                let shown: Vec<String> = names.into_iter().take(120).collect();
                let suffix = if total > shown.len() {
                    format!("\n... ({total} total entries)")
                } else {
                    String::new()
                };
                return UserContentPart::Text(format!(
                    "<attached_folder path=\"{display_path}\">\n{}{suffix}\n</attached_folder>",
                    shown.join("\n")
                ));
            }
        }

        if let Some((mime, is_image)) = infer_file_media_mime(&abs_path)
            && let Ok(bytes) = std::fs::read(&abs_path)
            && !bytes.is_empty()
            && bytes.len() <= MAX_MEDIA_BYTES
        {
            let encoded = BASE64.encode(&bytes);
            if is_image {
                return UserContentPart::ImageBase64 {
                    mime: mime.to_owned(),
                    data: encoded,
                };
            }
            return UserContentPart::FileBase64 {
                mime: mime.to_owned(),
                data: encoded,
                name: file.name.clone().or_else(|| {
                    abs_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(ToOwned::to_owned)
                }),
            };
        }

        if let Ok(raw_bytes) = std::fs::read(&abs_path)
            && !raw_bytes.iter().take(4096).any(|&b| b == 0)
        {
            let content = String::from_utf8_lossy(&raw_bytes);
            let (start, end) = lines.unwrap_or((1, MAX_INLINE_LINES));
            let mut snippet = String::new();
            let mut truncated = false;
            for (zero_idx, line) in content.lines().enumerate() {
                let line_no = zero_idx + 1;
                if line_no < start {
                    continue;
                }
                if line_no > end || (line_no - start) >= MAX_INLINE_LINES {
                    truncated = true;
                    break;
                }
                if snippet.len() + line.len() + 16 > MAX_INLINE_BYTES {
                    truncated = true;
                    break;
                }
                let _ =
                    std::fmt::Write::write_fmt(&mut snippet, format_args!("{line_no}: {line}\n"));
            }
            if truncated {
                snippet.push_str("... [truncated]\n");
            }
            if !snippet.is_empty() {
                return if let Some((s, e)) = lines {
                    UserContentPart::Text(format!(
                        "<attached_file path=\"{display_path}\" lines=\"{s}-{e}\">\n{}</attached_file>",
                        snippet.trim_end()
                    ))
                } else {
                    UserContentPart::Text(format!(
                        "<attached_file path=\"{display_path}\">\n{}</attached_file>",
                        snippet.trim_end()
                    ))
                };
            }
        }

        if let Some((start, end)) = lines {
            return UserContentPart::Text(format!(
                "[Attached file: {display_path}#L{start}-L{end}]"
            ));
        }
        return UserContentPart::Text(
            match file
                .description
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(desc) => format!("[Attached file: {display_path} — {desc}]"),
                None => format!("[Attached file: {display_path}]"),
            },
        );
    }

    let label = file
        .name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(candidate_uri);
    UserContentPart::Text(format!("[Attached file: {label}]"))
}

fn build_chat_history(
    messages: &[SessionMessage],
    workspace_dir: &Path,
    skill_config: &SkillDiscoveryConfig,
    blobs: &HashMap<String, (String, Vec<u8>)>,
    allow_local_fs: bool,
    max_tool_result_chars: Option<usize>,
) -> Vec<ChatMessage> {
    let mut cached_skills = None;
    let mut out = Vec::new();
    for msg in messages {
        match msg {
            SessionMessage::User {
                text,
                files,
                agents,
                skills,
                ..
            } => {
                let mut parts = Vec::new();
                if let Some(agent_vals) = agents {
                    for agent_val in agent_vals {
                        let name = agent_val
                            .get("name")
                            .or_else(|| agent_val.get("id"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or_default();
                        if !name.is_empty() {
                            parts.push(UserContentPart::Text(format!(
                                "<mentioned_agent name=\"{name}\">The user explicitly referenced `@{name}` in this turn.</mentioned_agent>"
                            )));
                        }
                    }
                }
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
                        if allow_local_fs {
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
                                parts.push(UserContentPart::Text(format!(
                                    "[Attached skill: {name}]"
                                )));
                            }
                        } else {
                            parts.push(UserContentPart::Text(format!("[Attached skill: {name}]")));
                        }
                    }
                }
                if !text.is_empty() {
                    parts.push(UserContentPart::Text(text.clone()));
                }
                for file in files {
                    parts.push(resolve_attached_file_part(
                        file,
                        workspace_dir,
                        blobs,
                        allow_local_fs,
                    ));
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
                        AssistantContent::Reasoning { text, native, .. }
                            if !text.is_empty() || native.is_some() =>
                        {
                            if let Some(native_val) = native {
                                assistant_blocks.push(AssistantMessageBlock::ReasoningNative {
                                    text: text.clone(),
                                    native: native_val.clone(),
                                });
                            } else {
                                assistant_blocks
                                    .push(AssistantMessageBlock::Reasoning(text.clone()));
                            }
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
                                let joined = truncate_tool_text_for_llm(
                                    content
                                        .iter()
                                        .filter_map(|c| match c {
                                            ToolOutputContent::Text { text } => Some(text.as_str()),
                                            ToolOutputContent::File { .. }
                                            | ToolOutputContent::Image { .. } => None,
                                        })
                                        .collect::<Vec<_>>()
                                        .join("\n"),
                                    max_tool_result_chars,
                                );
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

fn truncate_tool_text_for_llm(text: String, max_chars: Option<usize>) -> String {
    let Some(limit) = max_chars.filter(|&n| n > 0) else {
        return text;
    };
    let char_count = text.chars().count();
    if char_count <= limit {
        return text;
    }
    let cutoff = text
        .char_indices()
        .nth(limit)
        .map_or(text.len(), |(idx, _)| idx);
    let omitted = char_count.saturating_sub(limit);
    format!(
        "{}\n\n[tool output truncated: omitted {omitted} chars to fit budget ({limit} chars)]",
        &text[..cutoff]
    )
}

fn merge_reasoning_metadata(target: &mut Option<Value>, incoming: &Value) {
    let Some(inc_obj) = incoming.as_object() else {
        return;
    };
    let root = target.get_or_insert_with(|| json!({}));
    let Some(dst) = root.as_object_mut() else {
        return;
    };
    for (k, v) in inc_obj {
        if k == "signatureDelta"
            && let Some(delta) = v.as_str()
        {
            let existing = dst
                .get("signature")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            dst.insert(
                "signature".to_owned(),
                Value::String(format!("{existing}{delta}")),
            );
        } else {
            dst.insert(k.clone(), v.clone());
        }
    }
}

fn rebind_message_session_id(msg: &mut SessionMessage, target_session_id: &str) {
    match msg {
        SessionMessage::User { session_id, .. }
        | SessionMessage::Assistant { session_id, .. }
        | SessionMessage::System { session_id, .. }
        | SessionMessage::Skill { session_id, .. }
        | SessionMessage::Synthetic { session_id, .. }
        | SessionMessage::Compaction { session_id, .. }
        | SessionMessage::Shell { session_id, .. }
        | SessionMessage::AgentSwitched { session_id, .. }
        | SessionMessage::ModelSwitched { session_id, .. }
        | SessionMessage::LocationSwitched { session_id, .. }
        | SessionMessage::Idle { session_id, .. } => {
            target_session_id.clone_into(session_id);
        }
    }
}

fn estimate_chat_tokens(messages: &[ChatMessage], system: &[String]) -> u64 {
    let mut chars: u64 = system.iter().map(|s| s.len() as u64).sum();
    let mut media_tokens: u64 = 0;
    for msg in messages {
        match msg {
            ChatMessage::User(parts) => {
                for p in parts {
                    match p {
                        UserContentPart::Text(t) => chars = chars.saturating_add(t.len() as u64),
                        UserContentPart::ImageBase64 { .. }
                        | UserContentPart::FileBase64 { .. } => {
                            media_tokens = media_tokens.saturating_add(1_200);
                        }
                    }
                }
            }
            ChatMessage::Assistant(blocks) => {
                for b in blocks {
                    match b {
                        AssistantMessageBlock::Text(t) | AssistantMessageBlock::Reasoning(t) => {
                            chars = chars.saturating_add(t.len() as u64);
                        }
                        AssistantMessageBlock::ReasoningNative { text, .. } => {
                            chars = chars.saturating_add(text.len() as u64);
                        }
                        AssistantMessageBlock::ToolCall {
                            name, arguments, ..
                        } => {
                            chars = chars.saturating_add(name.len() as u64);
                            chars = chars.saturating_add(arguments.to_string().len() as u64);
                        }
                    }
                }
            }
            ChatMessage::ToolResult { content, .. } => {
                chars = chars.saturating_add(content.len() as u64);
            }
        }
    }
    // Conservative ~3.5 chars/token average across English, code, and CJK text.
    (chars / 3).saturating_add(media_tokens)
}

fn is_context_overflow_error(err: &pigu_providers::ProviderError) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    [
        "context_length_exceeded",
        "maximum context length",
        "prompt is too long",
        "exceeds the context window",
        "context window exceeded",
        "too many tokens",
        "input is too long",
        "token limit exceeded",
    ]
    .iter()
    .any(|needle| msg.contains(needle))
}

fn load_dynamic_swarm_prompt_block(data_dir: &Path, session: &SessionInfo) -> Option<String> {
    let swarm_id = session
        .metadata
        .as_ref()
        .and_then(|m| m.get(SWARM_ROOT_SESSION_METADATA_KEY))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&session.id);
    let safe_id: String = swarm_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let path = data_dir.join("pigu-swarms").join(format!("{safe_id}.json"));
    let raw = std::fs::read_to_string(path).ok()?;
    let doc: Value = serde_json::from_str(&raw).ok()?;
    let members = doc.get("members").and_then(Value::as_array)?;
    if members.len() <= 1 {
        return None;
    }

    let self_name = session
        .metadata
        .as_ref()
        .and_then(|m| m.get(SWARM_MEMBER_METADATA_KEY))
        .and_then(Value::as_str)
        .unwrap_or("leader");
    let mut lines = vec![format!(
        "<pigu_swarm_state swarmID=\"{swarm_id}\" you=\"@{self_name}\">"
    )];
    lines.push("Members:".to_owned());
    for m in members {
        let name = m.get("name").and_then(Value::as_str).unwrap_or("worker");
        let role = m.get("role").and_then(Value::as_str).unwrap_or("worker");
        let status = m.get("status").and_then(Value::as_str).unwrap_or("waiting");
        let wt = m
            .pointer("/worktree/directory")
            .and_then(Value::as_str)
            .map(|d| format!(" worktree={d}"))
            .unwrap_or_default();
        let remote = m
            .pointer("/target/serverName")
            .or_else(|| m.pointer("/target/serverKey"))
            .and_then(Value::as_str)
            .map(|h| format!(" ssh={h}"))
            .unwrap_or_default();
        lines.push(format!("- @{name} ({role}, {status}){wt}{remote}"));
    }
    if let Some(tasks) = doc.get("tasks").and_then(Value::as_array)
        && !tasks.is_empty()
    {
        lines.push("Tasks:".to_owned());
        for t in tasks.iter().take(12) {
            let tid = t.get("id").and_then(Value::as_str).unwrap_or("");
            let title = t.get("title").and_then(Value::as_str).unwrap_or("");
            let status = t.get("status").and_then(Value::as_str).unwrap_or("pending");
            let owner = t
                .get("owner")
                .and_then(Value::as_str)
                .map(|o| format!(" @{o}"))
                .unwrap_or_default();
            lines.push(format!("- [{status}] {tid}: {title}{owner}"));
        }
    }
    if let Some(msgs) = doc.get("messages").and_then(Value::as_array)
        && !msgs.is_empty()
    {
        lines.push("Recent Board Messages:".to_owned());
        let start = msgs.len().saturating_sub(5);
        for msg in &msgs[start..] {
            let from = msg.get("from").and_then(Value::as_str).unwrap_or("user");
            let text: String = msg
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .chars()
                .take(180)
                .collect();
            lines.push(format!("- @{from}: {text}"));
        }
    }
    lines.push("</pigu_swarm_state>".to_owned());
    Some(lines.join("\n"))
}

#[allow(clippy::cast_precision_loss)]
fn compute_usage_cost(cost: &pigu_schema::provider::ModelCost, usage: &TokenUsage) -> f64 {
    const PER_MILLION: f64 = 1_000_000.0;
    let total = (usage.input as f64 * cost.input
        + usage.output as f64 * cost.output
        + usage.cache.read as f64 * cost.cache_read
        + usage.cache.write as f64 * cost.cache_write)
        / PER_MILLION;
    if total.is_finite() && total > 0.0 {
        total
    } else {
        0.0
    }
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
                base_url: None,
                modality: None,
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
                ..SessionEngineConfig::default()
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
            .await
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
        let (messages, _) = engine
            .list_messages(&session.id, 50, 0, false)
            .await
            .unwrap();
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0].message_type(), "user");
        assert_eq!(messages[1].message_type(), "assistant");
        assert_eq!(messages[2].message_type(), "assistant");
        assert_eq!(messages[3].message_type(), "idle");

        // Verify cumulative tokens recorded on session
        let refreshed = engine.get_session(&session.id).await.unwrap();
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
        let ctx = engine.load_context(&session.id).await.unwrap();
        assert_eq!(ctx[0].message_type(), "compaction");
    }

    #[tokio::test]
    async fn pauses_shell_tool_for_interactive_permission_reply_then_completes() {
        let dir = TempDir::new().unwrap();
        let engine = make_engine(&dir, "shell-permission", false);
        let mut sse_rx = engine.bus().subscribe();
        let session = engine
            .create_session(&SessionCreateInput::default())
            .await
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
        let refreshed = engine.get_session(&session.id).await.unwrap();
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
                base_url: None,
                modality: None,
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
                ..SessionEngineConfig::default()
            },
            db,
            providers,
            McpManager::new(),
        );
        let session = engine
            .create_session(&SessionCreateInput::default())
            .await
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
        let refreshed = engine.get_session(&session.id).await.unwrap();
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
                base_url: None,
                modality: None,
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
                ..SessionEngineConfig::default()
            },
            db,
            providers,
            McpManager::new(),
        );
        let mut rx = engine.bus().subscribe();
        let session = engine
            .create_session(&SessionCreateInput::default())
            .await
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
        let refreshed = engine.get_session(&session.id).await.unwrap();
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
                        UserContentPart::ImageBase64 { .. }
                        | UserContentPart::FileBase64 { .. } => false,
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
                base_url: None,
                modality: None,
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
                ..SessionEngineConfig::default()
            },
            db,
            providers,
            McpManager::new(),
        );
        let session = engine
            .create_session(&SessionCreateInput::default())
            .await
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
        let refreshed = engine.get_session(&session.id).await.unwrap();
        assert_eq!(refreshed.outcome, Some(SessionOutcome::Succeeded));
        let (msgs, _) = engine
            .list_messages(&session.id, 20, 0, false)
            .await
            .unwrap();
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
                base_url: None,
                modality: None,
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
                ..SessionEngineConfig::default()
            },
            db,
            providers,
            McpManager::new(),
        );
        let mut sse = engine.bus().subscribe();
        let session = engine
            .create_session(&SessionCreateInput::default())
            .await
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

        let (msgs, _) = engine
            .list_messages(&session.id, 10, 0, false)
            .await
            .unwrap();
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
                base_url: None,
                modality: None,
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
                ..SessionEngineConfig::default()
            },
            db,
            providers,
            McpManager::new(),
        );
        let session = engine
            .create_session(&SessionCreateInput::default())
            .await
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
        let final_session = engine.get_session(&session.id).await.unwrap();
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
                    namespace: None,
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
                base_url: None,
                modality: None,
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
                ..SessionEngineConfig::default()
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
            .await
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
                    UserContentPart::ImageBase64 { .. } | UserContentPart::FileBase64 { .. } => {
                        None
                    }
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

    #[tokio::test]
    async fn native_session_id_persists_immediately_mid_stream_and_prunes_race_duplicate() {
        struct GatedNativeCliProvider {
            emitted_sid: Arc<tokio::sync::Notify>,
            allow_finish: Arc<tokio::sync::Notify>,
        }

        #[async_trait::async_trait]
        impl LlmProvider for GatedNativeCliProvider {
            async fn stream(
                &self,
                _request: ChatRequest,
                tx: mpsc::Sender<ProviderResult<StreamChunk>>,
                _cancel: CancellationToken,
            ) -> ProviderResult<()> {
                let _ = tx
                    .send(Ok(StreamChunk::NativeSessionId(
                        "codex-midstream-99".into(),
                    )))
                    .await;
                let _ = tx
                    .send(Ok(StreamChunk::ReasoningDelta("thinking...".into())))
                    .await;
                self.emitted_sid.notify_one();
                self.allow_finish.notified().await;
                let _ = tx.send(Ok(StreamChunk::TextDelta("done".into()))).await;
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
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();

        // Simulate a race where the 8s external sync already inserted the duplicate ses_ext_* row
        // right before NativeSessionId arrived on stdout.
        let expected_dup_ids = owned_external_ids_for_native_session(
            "ses_owner",
            None,
            Some(ExternalSourceApp::Codex),
            "codex-midstream-99",
        );
        let dup_id = expected_dup_ids.iter().next().unwrap().clone();
        db.upsert_external_session(&pigu_db::ExternalSessionUpsert {
            id: dup_id.clone(),
            source: "codex".into(),
            source_label: "Codex".into(),
            external_id: "codex-midstream-99".into(),
            directory: workspace.display().to_string(),
            title: "Duplicate rollout".into(),
            model: Some("gpt-5.4".into()),
            created_at: 1000,
            updated_at: 1500,
            synced_file_size: 64,
            synced_mtime_ms: 1500,
            file_path: "/tmp/codex-midstream-99.jsonl".into(),
            entries: vec![pigu_schema::session::ExternalTranscriptEntry::User {
                text: "hello".into(),
                time: 1000,
            }],
        })
        .unwrap();
        assert!(db.get_session(&dup_id).unwrap().is_some());

        let emitted_sid = Arc::new(tokio::sync::Notify::new());
        let allow_finish = Arc::new(tokio::sync::Notify::new());
        let providers = ProviderRegistry::empty();
        let mut models = BTreeMap::new();
        models.insert(
            "codex/gpt-5.4".into(),
            ModelInfo {
                id: "codex/gpt-5.4".into(),
                provider_id: "local".into(),
                name: "Codex".into(),
                protocol: None,
                model_type: "chat".into(),
                limit: ModelLimit::default(),
                cost: ModelCost::default(),
                capabilities: ModelCapabilities::default(),
                variants: Vec::new(),
                status: "active".into(),
                base_url: None,
                modality: None,
            },
        );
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
            Arc::new(GatedNativeCliProvider {
                emitted_sid: Arc::clone(&emitted_sid),
                allow_finish: Arc::clone(&allow_finish),
            }),
        );

        let engine = SessionEngine::new(
            SessionEngineConfig {
                default_directory: workspace.clone(),
                home_dir: dir.path().join("home"),
                config_dir: dir.path().join("config"),
                memory_data_dir: dir.path().join("data"),
                auto_approve_permissions: true,
                ..SessionEngineConfig::default()
            },
            db.clone(),
            providers,
            McpManager::new(),
        );
        let mut sub = engine.bus().subscribe();

        let session = engine
            .create_session(&SessionCreateInput {
                model: Some(ModelRef {
                    provider_id: "local".into(),
                    id: "codex/gpt-5.4".into(),
                    variant: None,
                }),
                ..SessionCreateInput::default()
            })
            .await
            .unwrap();

        engine
            .prompt(
                &session.id,
                SessionPromptInput {
                    text: "hello".into(),
                    ..SessionPromptInput::default()
                },
            )
            .await
            .unwrap();

        emitted_sid.notified().await;

        // Wait briefly for the engine loop to process the NativeSessionId chunk while still mid-stream.
        let mut persisted_mid_stream = false;
        for _ in 0..40 {
            if let Ok(Some(live)) = db.get_session(&session.id)
                && live
                    .metadata
                    .as_ref()
                    .and_then(|m| m.get("nativeSessionID"))
                    .and_then(Value::as_str)
                    == Some("codex-midstream-99")
            {
                persisted_mid_stream = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            persisted_mid_stream,
            "nativeSessionID must be persisted immediately mid-stream before step completion"
        );

        let live_meta = db
            .get_session(&session.id)
            .unwrap()
            .unwrap()
            .metadata
            .unwrap();
        assert_eq!(live_meta["nativeSessionSource"], json!("codex"));
        let (owned_ids, _) = db.list_owned_external_child_refs().unwrap();
        assert!(
            owned_ids.contains(&dup_id),
            "mid-stream external sync must already see the native CLI session as owned"
        );
        assert!(
            db.get_session(&dup_id).unwrap().is_none(),
            "race-created duplicate ses_ext_* row must be pruned immediately"
        );

        allow_finish.notify_one();
        engine.wait(&session.id).await.unwrap();

        let mut saw_deleted_event = false;
        while let Ok(ev) = sub.try_recv() {
            if ev.event_type == event_types::SESSION_DELETED
                && ev.data.get("sessionID").and_then(Value::as_str) == Some(dup_id.as_str())
            {
                saw_deleted_event = true;
            }
        }
        assert!(
            saw_deleted_event,
            "pruning a race duplicate must emit session.deleted on the event bus"
        );
    }

    #[tokio::test]
    async fn cross_engine_model_switch_detaches_old_native_id_and_reasoning_closes_before_text() {
        struct SequenceProvider {
            seen_native_ids: std::sync::Mutex<Vec<Option<String>>>,
        }

        #[async_trait::async_trait]
        impl LlmProvider for SequenceProvider {
            async fn stream(
                &self,
                request: ChatRequest,
                tx: mpsc::Sender<ProviderResult<StreamChunk>>,
                _cancel: CancellationToken,
            ) -> ProviderResult<()> {
                self.seen_native_ids
                    .lock()
                    .unwrap()
                    .push(request.native_session_id.clone());
                if request.model.id.starts_with("claude/") {
                    let _ = tx
                        .send(Ok(StreamChunk::NativeSessionId("claude-sid-1".into())))
                        .await;
                } else if request.model.id.starts_with("codex/") {
                    let _ = tx
                        .send(Ok(StreamChunk::NativeSessionId("codex-sid-2".into())))
                        .await;
                }
                let _ = tx
                    .send(Ok(StreamChunk::ReasoningDelta("step thinking".into())))
                    .await;
                let _ = tx
                    .send(Ok(StreamChunk::TextDelta("step answer".into())))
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
        let workspace = dir.path().join("repo");
        std::fs::create_dir_all(&workspace).unwrap();
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();

        let providers = ProviderRegistry::empty();
        let seq_provider = Arc::new(SequenceProvider {
            seen_native_ids: std::sync::Mutex::new(Vec::new()),
        });
        let mut local_models = BTreeMap::new();
        for mid in ["claude/sonnet", "codex/gpt-5.4"] {
            local_models.insert(
                mid.into(),
                ModelInfo {
                    id: mid.into(),
                    provider_id: "local".into(),
                    name: mid.into(),
                    protocol: None,
                    model_type: "chat".into(),
                    limit: ModelLimit::default(),
                    cost: ModelCost::default(),
                    capabilities: ModelCapabilities::default(),
                    variants: Vec::new(),
                    status: "active".into(),
                    base_url: None,
                    modality: None,
                },
            );
        }
        providers.register_override(
            ProviderInfo {
                id: "local".into(),
                name: "Local".into(),
                source: "local".into(),
                env: Vec::new(),
                base_url: None,
                available: true,
                binary_path: None,
                models: local_models,
            },
            seq_provider.clone(),
        );
        let mut cloud_models = BTreeMap::new();
        cloud_models.insert(
            "gpt-5".into(),
            ModelInfo {
                id: "gpt-5".into(),
                provider_id: "openai".into(),
                name: "GPT-5".into(),
                protocol: None,
                model_type: "chat".into(),
                limit: ModelLimit::default(),
                cost: ModelCost::default(),
                capabilities: ModelCapabilities::default(),
                variants: Vec::new(),
                status: "active".into(),
                base_url: None,
                modality: None,
            },
        );
        providers.register_override(
            ProviderInfo {
                id: "openai".into(),
                name: "OpenAI".into(),
                source: "api".into(),
                env: Vec::new(),
                base_url: None,
                available: true,
                binary_path: None,
                models: cloud_models,
            },
            seq_provider.clone(),
        );

        let engine = SessionEngine::new(
            SessionEngineConfig {
                default_directory: workspace.clone(),
                home_dir: dir.path().join("home"),
                config_dir: dir.path().join("config"),
                memory_data_dir: dir.path().join("data"),
                auto_approve_permissions: true,
                ..SessionEngineConfig::default()
            },
            db.clone(),
            providers,
            McpManager::new(),
        );
        let mut sub = engine.bus().subscribe();

        let session = engine
            .create_session(&SessionCreateInput {
                model: Some(ModelRef {
                    provider_id: "local".into(),
                    id: "claude/sonnet".into(),
                    variant: None,
                }),
                ..SessionCreateInput::default()
            })
            .await
            .unwrap();

        // Turn 1: Claude creates `claude-sid-1`.
        engine
            .prompt(
                &session.id,
                SessionPromptInput {
                    text: "turn 1".into(),
                    ..SessionPromptInput::default()
                },
            )
            .await
            .unwrap();
        engine.wait(&session.id).await.unwrap();

        // Verify reasoning closed BEFORE text started on SSE bus.
        let mut order = Vec::new();
        while let Ok(ev) = sub.try_recv() {
            if matches!(
                ev.event_type.as_str(),
                event_types::SESSION_REASONING_STARTED
                    | event_types::SESSION_REASONING_ENDED
                    | event_types::SESSION_TEXT_STARTED
                    | event_types::SESSION_TEXT_ENDED
            ) {
                order.push(ev.event_type);
            }
        }
        assert_eq!(
            order,
            vec![
                event_types::SESSION_REASONING_STARTED,
                event_types::SESSION_REASONING_ENDED,
                event_types::SESSION_TEXT_STARTED,
                event_types::SESSION_TEXT_ENDED,
            ]
        );

        // Turn 2: Switch to Codex -> must NOT receive Claude's `claude-sid-1`!
        engine
            .switch_model(
                &session.id,
                &ModelRef {
                    provider_id: "local".into(),
                    id: "codex/gpt-5.4".into(),
                    variant: None,
                },
            )
            .await
            .unwrap();
        engine
            .prompt(
                &session.id,
                SessionPromptInput {
                    text: "turn 2".into(),
                    ..SessionPromptInput::default()
                },
            )
            .await
            .unwrap();
        engine.wait(&session.id).await.unwrap();

        // Turn 3: Switch to Cloud -> must detach `codex-sid-2`.
        engine
            .switch_model(
                &session.id,
                &ModelRef {
                    provider_id: "openai".into(),
                    id: "gpt-5".into(),
                    variant: None,
                },
            )
            .await
            .unwrap();
        engine
            .prompt(
                &session.id,
                SessionPromptInput {
                    text: "turn 3".into(),
                    ..SessionPromptInput::default()
                },
            )
            .await
            .unwrap();
        engine.wait(&session.id).await.unwrap();

        // Turn 4: Switch back to Codex -> must receive None (not stale pre-cloud `codex-sid-2`)!
        engine
            .switch_model(
                &session.id,
                &ModelRef {
                    provider_id: "local".into(),
                    id: "codex/gpt-5.4".into(),
                    variant: None,
                },
            )
            .await
            .unwrap();
        engine
            .prompt(
                &session.id,
                SessionPromptInput {
                    text: "turn 4".into(),
                    ..SessionPromptInput::default()
                },
            )
            .await
            .unwrap();
        engine.wait(&session.id).await.unwrap();

        let seen = seq_provider.seen_native_ids.lock().unwrap().clone();
        assert_eq!(seen, vec![None, None, None, None]);

        // Both retired Claude and Codex upstream threads must remain owned by the session!
        let (owned_ids, _) = db.list_owned_external_child_refs().unwrap();
        for (src, sid) in [
            (ExternalSourceApp::Claude, "claude-sid-1"),
            (ExternalSourceApp::Codex, "codex-sid-2"),
        ] {
            let expected = owned_external_ids_for_native_session(&session.id, None, Some(src), sid);
            assert!(expected.iter().all(|id| owned_ids.contains(id)));
        }

        // Verify fork emits `session.forked` (NOT `session.created`) and archived filter isolates archived rows.
        while sub.try_recv().is_ok() {}
        let forked = engine.fork_session(&session.id, None).await.unwrap();
        let mut saw_forked = false;
        let mut saw_created = false;
        while let Ok(ev) = sub.try_recv() {
            if ev.event_type == event_types::SESSION_FORKED
                && ev.data["sessionID"] == json!(forked.id)
            {
                saw_forked = true;
            }
            if ev.event_type == event_types::SESSION_CREATED
                && ev.data["sessionID"] == json!(forked.id)
            {
                saw_created = true;
            }
        }
        assert!(saw_forked && !saw_created);

        engine
            .update_session(
                &forked.id,
                &SessionUpdateInput {
                    archived: Some(true),
                    ..SessionUpdateInput::default()
                },
            )
            .await
            .unwrap();
        let (archived_only, _) = engine
            .list_sessions(&SessionListFilter {
                archived: Some(true),
                limit: 50,
                ..SessionListFilter::default()
            })
            .await
            .unwrap();
        assert_eq!(archived_only.len(), 1);
        assert_eq!(archived_only[0].id, forked.id);

        // Verify latest-user reasoningEffort does not bleed from Turn 1 into Turn 2.
        let msgs = vec![
            SessionMessage::User {
                id: "m1".into(),
                session_id: session.id.clone(),
                text: "first".into(),
                files: Vec::new(),
                agents: None,
                skills: None,
                metadata: Some(json!({ "reasoningEffort": "high" })),
                time: CreatedTime { created: 1 },
            },
            SessionMessage::User {
                id: "m2".into(),
                session_id: session.id.clone(),
                text: "second".into(),
                files: Vec::new(),
                agents: None,
                skills: None,
                metadata: None,
                time: CreatedTime { created: 2 },
            },
        ];
        assert_eq!(extract_latest_user_reasoning_effort(&msgs), None);
    }

    #[tokio::test]
    async fn direct_shell_executes_without_permission_hang_when_auto_approve_disabled() {
        let dir = TempDir::new().unwrap();
        let engine = make_engine(&dir, "simple", false);
        let session = engine
            .create_session(&SessionCreateInput::default())
            .await
            .unwrap();

        let ok_msg = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            engine.run_direct_shell(&session.id, None, "echo DIRECT_OK".into()),
        )
        .await
        .expect("direct !shell must not hang waiting for tool permission approval")
        .unwrap();
        let fail_msg = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            engine.run_direct_shell(&session.id, None, "echo DIRECT_FAIL && exit 2".into()),
        )
        .await
        .expect("failing direct !shell must not hang waiting for tool permission approval")
        .unwrap();

        let ok_json = serde_json::to_value(&ok_msg).unwrap();
        assert_eq!(ok_json["type"], "shell");
        assert_eq!(ok_json["status"], "exited");
        assert_eq!(ok_json["exit"], 0);
        assert!(
            ok_json["output"]["output"]
                .as_str()
                .is_some_and(|s| s.contains("DIRECT_OK"))
        );

        let fail_json = serde_json::to_value(&fail_msg).unwrap();
        assert_eq!(fail_json["type"], "shell");
        assert_eq!(fail_json["status"], "exited");
        assert_eq!(fail_json["exit"], 2);
        assert!(
            fail_json["output"]["output"]
                .as_str()
                .is_some_and(|s| s.contains("DIRECT_FAIL"))
        );
    }
}
