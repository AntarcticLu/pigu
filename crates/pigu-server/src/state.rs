//! Shared state and configuration for `pigu-server`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use pigu_core::{SessionEngine, SessionEngineConfig};
use pigu_db::{EXTERNAL_PARSER_VERSION, ExternalSessionUpsert, OpenOptions, PiguDb, PiguPaths};
use pigu_mobile::{MobileManager, MobileManagerConfig};
use pigu_providers::ProviderRegistry;
use pigu_pty::external::{
    ExternalTombstones, discover_external_sessions, make_external_session_id,
    refresh_single_external_session,
};
use pigu_pty::memory::{MemoryStore, MemoryStoreConfig};
use pigu_pty::pty::{PtyManager, TicketStore};
use pigu_pty::skill::SkillDiscoveryConfig;
use pigu_schema::session::ExternalSyncReport;
use pigu_swarm::{RemoteServerRegistry, SubagentManager, SwarmManager};
use pigu_tools::McpManager;
use tracing::{info, warn};

use crate::notebook::NotebookKernelManager;

const SINGLE_SESSION_REFRESH_COOLDOWN_MS: i64 = 15_000;
const BACKGROUND_FULL_SYNC_MIN_COOLDOWN_MS: i64 = 300_000;
const BACKGROUND_FULL_SYNC_MAX_COOLDOWN_MS: i64 = 900_000;

#[derive(Debug, Clone, PartialEq, Eq)]
struct SyncedSessionFingerprint {
    updated_at: i64,
    file_size: u64,
    entry_count: usize,
    cwd: String,
    title: String,
}

/// Configuration used to initialize [`PiguServerState`].
#[derive(Debug, Clone)]
pub struct PiguServerConfig {
    /// Default working directory when a request omits `location[directory]`.
    pub default_directory: PathBuf,
    /// User home directory.
    pub home_dir: PathBuf,
    /// User Pigu config directory (`~/.config/pigu`).
    pub config_dir: PathBuf,
    /// Data directory used by the Memory store (`~/.local/share/pigu` in standalone mode,
    /// or configurable for Phase 1 Strangler-Fig coexistence).
    pub memory_data_dir: PathBuf,
    /// Active listen URLs advertised by `/api/info`.
    pub advertised_urls: Vec<String>,
    /// Optional password protecting standalone HTTP routes via HTTP Basic Auth.
    pub password: Option<String>,
    /// Additional explicitly allowed browser CORS origins beyond local/Tauri defaults.
    pub cors_origins: Vec<String>,
}

impl PiguServerConfig {
    /// Builds a pure-Pigu standalone configuration from resolved system paths.
    #[must_use]
    pub fn from_paths(paths: &PiguPaths) -> Self {
        let default_directory = std::env::current_dir().unwrap_or_else(|_| paths.home_dir.clone());
        Self {
            default_directory,
            home_dir: paths.home_dir.clone(),
            config_dir: paths.config_dir.clone(),
            memory_data_dir: paths.data_dir.clone(),
            advertised_urls: Vec::new(),
            password: None,
            cors_origins: Vec::new(),
        }
    }

    /// Builds the default pure-Pigu embedded configuration (`~/.local/share/pigu/`, `~/.config/pigu/`).
    #[must_use]
    pub fn pure_pigu() -> Self {
        Self::from_paths(&PiguPaths::resolve())
    }

    /// Builds a lightweight Phase 1 Strangler-Fig configuration for in-process embedding in Tauri.
    /// Does not trigger a heavy DB copy on desktop startup while legacy sidecar still owns sessions.
    #[must_use]
    pub fn for_strangler_fig() -> Self {
        let paths = PiguPaths::resolve();
        // During Phase 1 Strangler-Fig coexistence, if legacy sidecar's global memory dir exists
        // and pure pigu memory dir does not yet exist, share the active global memory dir so edits
        // made through the Rust Memory RPC are immediately visible to legacy LLM turns.
        let pigu_mem = paths.data_dir.join("memories").join("global");
        let memory_data_dir = if !pigu_mem.is_dir()
            && let Some(legacy_data) = &paths.legacy_data_dir
            && legacy_data.join("memories").join("global").is_dir()
        {
            legacy_data.clone()
        } else {
            paths.data_dir.clone()
        };

        let mut cfg = Self::from_paths(&paths);
        cfg.memory_data_dir = memory_data_dir;
        cfg
    }
}

/// Shared runtime state held by `pigu-server` Axum routers.
#[derive(Clone)]
pub struct PiguServerState {
    inner: Arc<PiguServerInner>,
}

struct PiguServerInner {
    config: PiguServerConfig,
    db: Option<PiguDb>,
    engine: Option<SessionEngine>,
    remotes: Option<RemoteServerRegistry>,
    subagents: Option<SubagentManager>,
    swarms: Option<SwarmManager>,
    mobile: Option<MobileManager>,
    pty: PtyManager,
    notebooks: NotebookKernelManager,
    tickets: TicketStore,
    memory: MemoryStore,
    skill_config: SkillDiscoveryConfig,
    external_sync_in_flight: Arc<AtomicBool>,
    last_external_sync_ms: Arc<AtomicI64>,
    next_external_sync_cooldown_ms: Arc<AtomicI64>,
    synced_session_fingerprints: Arc<Mutex<HashMap<String, SyncedSessionFingerprint>>>,
    external_refresh_cooldown: Arc<Mutex<HashMap<String, i64>>>,
}

impl PiguServerState {
    /// Creates server state without opening SQLite (used by Phase 1 Strangler-Fig in-process router).
    #[must_use]
    pub fn stateless(config: PiguServerConfig) -> Self {
        let memory = MemoryStore::new(MemoryStoreConfig {
            data_dir: config.memory_data_dir.clone(),
            home_dir: config.home_dir.clone(),
            config_dir: config.config_dir.clone(),
        });
        let skill_config = SkillDiscoveryConfig {
            home_dir: config.home_dir.clone(),
            config_dir: config.config_dir.clone(),
        };
        Self {
            inner: Arc::new(PiguServerInner {
                config,
                db: None,
                engine: None,
                remotes: None,
                subagents: None,
                swarms: None,
                mobile: None,
                pty: PtyManager::new(),
                notebooks: NotebookKernelManager::new(),
                tickets: TicketStore::new(),
                memory,
                skill_config,
                external_sync_in_flight: Arc::new(AtomicBool::new(false)),
                last_external_sync_ms: Arc::new(AtomicI64::new(0)),
                next_external_sync_cooldown_ms: Arc::new(AtomicI64::new(
                    BACKGROUND_FULL_SYNC_MIN_COOLDOWN_MS,
                )),
                synced_session_fingerprints: Arc::new(Mutex::new(HashMap::new())),
                external_refresh_cooldown: Arc::new(Mutex::new(HashMap::new())),
            }),
        }
    }

    /// Creates full standalone server state backed by `db` and auto-loaded providers + MCP manager.
    #[must_use]
    pub fn with_db(config: PiguServerConfig, db: PiguDb) -> Self {
        Self::with_db_options(config, db, false)
    }

    /// Creates full standalone server state backed by `db` with configurable headless auto-approval.
    #[must_use]
    pub fn with_db_options(
        config: PiguServerConfig,
        db: PiguDb,
        auto_approve_permissions: bool,
    ) -> Self {
        let creds = extract_active_db_credentials(&db);
        let providers =
            ProviderRegistry::load_with_credentials(&config.home_dir, &config.config_dir, &creds);
        let mcp = McpManager::new();
        let state = Self::with_engine_parts(
            config.clone(),
            db,
            providers,
            mcp.clone(),
            auto_approve_permissions,
        );
        // Hydrate configured MCP servers and starter cloud/CLI model catalogs asynchronously
        // so server startup stays non-blocking while discovering live models and tools.
        if tokio::runtime::Handle::try_current().is_ok() {
            let home_dir = config.home_dir.clone();
            let config_dir = config.config_dir.clone();
            let default_dir = config.default_directory.clone();
            let engine_opt = state.engine().cloned();
            let state_for_models = state.clone();
            tokio::spawn(async move {
                let to_connect = mcp
                    .load_from_config_dirs(&home_dir, &config_dir, Some(&default_dir))
                    .await;
                let dir_str = default_dir.display().to_string();
                for name in to_connect {
                    let mcp_clone = mcp.clone();
                    let engine_clone = engine_opt.clone();
                    let dir_clone = dir_str.clone();
                    tokio::spawn(async move {
                        let _ = mcp_clone.connect(&name).await;
                        if let Some(eng) = engine_clone {
                            let payload = serde_json::json!({
                                "server": name,
                                "name": name,
                                "action": "connected",
                            });
                            eng.bus().publish(
                                pigu_schema::event::event_types::MCP_STATUS_CHANGED,
                                Some(&dir_clone),
                                payload.clone(),
                            );
                            eng.bus().publish(
                                pigu_schema::event::event_types::MCP_RESOURCES_CHANGED,
                                Some(&dir_clone),
                                payload,
                            );
                        }
                    });
                }
            });

            // Background provider model hydration for env / DB / cc-switch API keys that only have
            // starter fallback models, plus initial Antigravity model cache seeding.
            let hydrate_home = config.home_dir;
            let hydrate_cfg = config.config_dir;
            let hydrate_dir = config.default_directory.display().to_string();
            tokio::spawn(async move {
                let Some(eng) = state_for_models.engine() else {
                    return;
                };
                let registry = eng.providers().clone();
                let http = registry.http_client().clone();
                let mut any_expanded = false;
                for ep in registry.cloud_endpoints_snapshot() {
                    if ep.api_key.trim().is_empty() {
                        continue;
                    }
                    let model_count = registry
                        .get_provider(&ep.provider_id)
                        .map_or(0, |p| p.models.len());
                    if model_count <= 6 {
                        let discovered =
                            pigu_providers::fetch_remote_models(&http, &ep.base_url, &ep.api_key)
                                .await;
                        if registry.merge_discovered_models(
                            &ep.provider_id,
                            &hydrate_cfg,
                            &discovered,
                        ) {
                            any_expanded = true;
                        }
                    }
                }
                let agy_cache_exists = hydrate_home
                    .join(".gemini")
                    .join("antigravity")
                    .join("pigu-models-cache.json")
                    .is_file()
                    || hydrate_home
                        .join(".gemini")
                        .join("antigravity-cli")
                        .join("pigu-models-cache.json")
                        .is_file();
                if !agy_cache_exists
                    && pigu_providers::refresh_agy_models_cache(&hydrate_home).await
                {
                    state_for_models.reload_providers(Some(&hydrate_dir));
                    any_expanded = true;
                }
                if any_expanded {
                    eng.bus().publish(
                        pigu_schema::event::event_types::CREDENTIAL_UPDATED,
                        Some(&hydrate_dir),
                        serde_json::json!({}),
                    );
                }
            });
        }
        state
    }

    /// Creates full standalone server state with explicitly supplied `providers` and `mcp` (ideal for tests).
    #[must_use]
    pub fn with_engine_parts(
        config: PiguServerConfig,
        db: PiguDb,
        providers: ProviderRegistry,
        mcp: McpManager,
        auto_approve_permissions: bool,
    ) -> Self {
        let memory = MemoryStore::new(MemoryStoreConfig {
            data_dir: config.memory_data_dir.clone(),
            home_dir: config.home_dir.clone(),
            config_dir: config.config_dir.clone(),
        });
        let skill_config = SkillDiscoveryConfig {
            home_dir: config.home_dir.clone(),
            config_dir: config.config_dir.clone(),
        };
        let engine = SessionEngine::new(
            SessionEngineConfig {
                default_directory: config.default_directory.clone(),
                home_dir: config.home_dir.clone(),
                config_dir: config.config_dir.clone(),
                memory_data_dir: config.memory_data_dir.clone(),
                auto_approve_permissions,
                ..SessionEngineConfig::default()
            },
            db.clone(),
            providers,
            mcp,
        );
        let remotes = RemoteServerRegistry::new();
        let subagents = SubagentManager::new(
            engine.clone(),
            remotes.clone(),
            config.config_dir.clone(),
            config.home_dir.clone(),
        );
        let swarms = SwarmManager::new(
            engine.clone(),
            remotes.clone(),
            config.memory_data_dir.clone(),
        );
        // Register SubAgent (`subagent`, `subagent_create`, `subagent_list`) & Team/Swarm tools.
        for tool in subagents.tools() {
            engine.tools().register_tool(tool);
        }
        for tool in swarms.tools() {
            engine.tools().register_tool(tool);
        }
        let mobile = MobileManager::new(
            MobileManagerConfig {
                data_dir: config.memory_data_dir.clone(),
                legacy_data_dir: PiguPaths::resolve().legacy_data_dir,
                legacy_config_dir: Some(config.home_dir.join(".config").join("opencode")),
                default_directory: config.default_directory.clone(),
                auto_connect: false,
            },
            engine.clone(),
            remotes.clone(),
        );
        Self {
            inner: Arc::new(PiguServerInner {
                config,
                db: Some(db),
                engine: Some(engine),
                remotes: Some(remotes),
                subagents: Some(subagents),
                swarms: Some(swarms),
                mobile: Some(mobile),
                pty: PtyManager::new(),
                notebooks: NotebookKernelManager::new(),
                tickets: TicketStore::new(),
                memory,
                skill_config,
                external_sync_in_flight: Arc::new(AtomicBool::new(false)),
                last_external_sync_ms: Arc::new(AtomicI64::new(0)),
                next_external_sync_cooldown_ms: Arc::new(AtomicI64::new(
                    BACKGROUND_FULL_SYNC_MIN_COOLDOWN_MS,
                )),
                synced_session_fingerprints: Arc::new(Mutex::new(HashMap::new())),
                external_refresh_cooldown: Arc::new(Mutex::new(HashMap::new())),
            }),
        }
    }

    /// Opens the default `pigu.db` (migrating once from legacy DB if needed) and builds full state.
    pub fn open_default(config: PiguServerConfig) -> pigu_db::DbResult<Self> {
        let paths = PiguPaths::resolve();
        let db = PiguDb::open(&OpenOptions::with_legacy_migration(
            paths.db_path,
            paths.legacy_db_path,
        ))?;
        Ok(Self::with_db(config, db))
    }

    /// Server configuration reference.
    #[must_use]
    pub fn config(&self) -> &PiguServerConfig {
        &self.inner.config
    }

    /// Optional SQLite database handle.
    #[must_use]
    pub fn db(&self) -> Option<&PiguDb> {
        self.inner.db.as_ref()
    }

    /// Optional Phase 2 [`SessionEngine`] handle (present in standalone mode).
    #[must_use]
    pub fn engine(&self) -> Option<&SessionEngine> {
        self.inner.engine.as_ref()
    }

    /// Optional Phase 3 [`RemoteServerRegistry`] shared between Swarm/`SubAgent` and Mobile.
    #[must_use]
    pub fn remotes(&self) -> Option<&RemoteServerRegistry> {
        self.inner.remotes.as_ref()
    }

    /// Optional Phase 3 [`SubagentManager`].
    #[must_use]
    pub fn subagents(&self) -> Option<&SubagentManager> {
        self.inner.subagents.as_ref()
    }

    /// Optional Phase 3 [`SwarmManager`].
    #[must_use]
    pub fn swarms(&self) -> Option<&SwarmManager> {
        self.inner.swarms.as_ref()
    }

    /// Optional Phase 3 [`MobileManager`].
    #[must_use]
    pub fn mobile(&self) -> Option<&MobileManager> {
        self.inner.mobile.as_ref()
    }

    /// Native `portable-pty` session manager.
    #[must_use]
    pub fn pty(&self) -> &PtyManager {
        &self.inner.pty
    }

    /// Single-use WebSocket ticket store.
    #[must_use]
    pub fn tickets(&self) -> &TicketStore {
        &self.inner.tickets
    }

    /// Visual Markdown memory store.
    #[must_use]
    pub fn memory(&self) -> &MemoryStore {
        &self.inner.memory
    }

    /// Skill discovery roots configuration.
    #[must_use]
    pub fn skill_config(&self) -> &SkillDiscoveryConfig {
        &self.inner.skill_config
    }

    /// Hot-reloads the live [`ProviderRegistry`] from disk, env, and active SQLite credentials,
    /// then emits `config.updated`, `provider.updated`, and `model.updated` SSE events with a valid location.
    pub fn reload_providers(&self, directory: Option<&str>) {
        let Some(engine) = self.engine() else {
            return;
        };
        let creds = self
            .db()
            .map(extract_active_db_credentials)
            .unwrap_or_default();
        engine.providers().reload_with_credentials(
            &self.inner.config.home_dir,
            &self.inner.config.config_dir,
            &creds,
        );
        let default_dir = self.inner.config.default_directory.display().to_string();
        let loc = directory
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(default_dir.as_str());
        engine.bus().publish(
            pigu_schema::event::event_types::CONFIG_UPDATED,
            Some(loc),
            serde_json::json!({}),
        );
        engine.bus().publish(
            pigu_schema::event::event_types::PROVIDER_UPDATED,
            Some(loc),
            serde_json::json!({}),
        );
        engine.bus().publish(
            pigu_schema::event::event_types::MODEL_UPDATED,
            Some(loc),
            serde_json::json!({}),
        );
    }

    /// Spawns a background scan syncing local external CLI sessions into `pigu.db`.
    pub fn spawn_startup_external_sync(&self) {
        self.spawn_external_sync_task(true);
    }

    /// Triggers a non-blocking background external session sync at most once per adaptive cooldown
    /// interval (called from `GET /api/session` so sidebar polling stays live without thrashing disk).
    pub fn maybe_trigger_background_external_sync(&self) {
        let now = now_epoch_ms();
        let last = self.inner.last_external_sync_ms.load(Ordering::Relaxed);
        let cooldown = self
            .inner
            .next_external_sync_cooldown_ms
            .load(Ordering::Relaxed)
            .max(BACKGROUND_FULL_SYNC_MIN_COOLDOWN_MS);
        if last > 0 && now.saturating_sub(last) < cooldown {
            return;
        }
        self.spawn_external_sync_task(false);
    }

    fn spawn_external_sync_task(&self, is_startup: bool) {
        let Some(db) = self.inner.db.clone() else {
            return;
        };
        if self
            .inner
            .external_sync_in_flight
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let home_dir = self.inner.config.home_dir.clone();
        let legacy_db = PiguPaths::resolve().legacy_db_path;
        let in_flight = Arc::clone(&self.inner.external_sync_in_flight);
        let last_sync = Arc::clone(&self.inner.last_external_sync_ms);
        let next_cooldown = Arc::clone(&self.inner.next_external_sync_cooldown_ms);
        let fingerprints = Arc::clone(&self.inner.synced_session_fingerprints);

        tokio::task::spawn_blocking(move || {
            let outcome = run_external_sync_internal(
                &db,
                &home_dir,
                legacy_db.as_deref(),
                is_startup,
                Some(&fingerprints),
            );
            last_sync.store(now_epoch_ms(), Ordering::SeqCst);
            if let Ok(report) = &outcome {
                let adaptive = i64::try_from(report.duration_ms.saturating_mul(10))
                    .unwrap_or(BACKGROUND_FULL_SYNC_MAX_COOLDOWN_MS)
                    .clamp(
                        BACKGROUND_FULL_SYNC_MIN_COOLDOWN_MS,
                        BACKGROUND_FULL_SYNC_MAX_COOLDOWN_MS,
                    );
                next_cooldown.store(adaptive, Ordering::Relaxed);
            }
            in_flight.store(false, Ordering::SeqCst);
            match outcome {
                Ok(report) => {
                    if is_startup || report.upserted > 0 {
                        info!(
                            startup = is_startup,
                            discovered = report.discovered,
                            upserted = report.upserted,
                            skipped = report.skipped,
                            duration_ms = report.duration_ms,
                            "external session sync completed"
                        );
                    }
                }
                Err(err) => {
                    warn!(startup = is_startup, error = %err, "external session sync failed");
                }
            }
        });
    }

    /// On-demand single-session backfill/refresh before `GET /api/session/{id}/message` returns.
    ///
    /// Fast no-op for native sessions and already-fresh external sessions; heals empty/1-message
    /// stubs, upgrades older `parserVersion` rows, and picks up newly appended external CLI turns.
    pub async fn refresh_external_session_on_demand(&self, session_id: &str) {
        if !session_id.starts_with("ses_ext_") {
            return;
        }
        if let Some(engine) = &self.inner.engine
            && engine.is_active(session_id).await
        {
            return;
        }
        let now = now_epoch_ms();
        {
            if let Ok(mut guard) = self.inner.external_refresh_cooldown.lock() {
                if guard.get(session_id).is_some_and(|&last| {
                    now.saturating_sub(last) < SINGLE_SESSION_REFRESH_COOLDOWN_MS
                }) {
                    return;
                }
                guard.insert(session_id.to_owned(), now);
                if guard.len() > 512 {
                    guard.retain(|_, &mut ts| {
                        now.saturating_sub(ts) < SINGLE_SESSION_REFRESH_COOLDOWN_MS
                    });
                }
            }
        }
        let Some(db) = self.inner.db.clone() else {
            return;
        };
        let home_dir = self.inner.config.home_dir.clone();
        let sid = session_id.to_owned();
        let _ = tokio::task::spawn_blocking(move || {
            let Ok(Some(target)) = db.get_external_session_refresh_target(&sid) else {
                return;
            };
            if target.native_detached {
                return;
            }
            let path_obj = Path::new(&target.file_path);
            let file_is_summary_or_missing = target.file_path.is_empty()
                || !path_obj.is_file()
                || path_obj.extension().is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("json")
                        || ext.eq_ignore_ascii_case("db")
                        || ext.eq_ignore_ascii_case("sqlite")
                });
            let file_changed =
                if !file_is_summary_or_missing && let Ok(meta) = std::fs::metadata(path_obj) {
                    let cur_size = meta.len();
                    let cur_mtime = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
                    cur_size != target.synced_file_size || cur_mtime != target.synced_mtime_ms
                } else {
                    false
                };

            let needs_refresh = target.message_count <= 1
                || target.parser_version < EXTERNAL_PARSER_VERSION
                || file_is_summary_or_missing
                || file_changed;
            if !needs_refresh {
                return;
            }

            if let Some(mut summary) = refresh_single_external_session(
                &home_dir,
                target.source,
                &target.external_id,
                &target.file_path,
                &target.directory,
                target.title.as_deref(),
            ) {
                // Always preserve the existing canonical session ID (`sid`) so sources whose
                // discovery ID was hashed from relative path (Cursor/WorkBuddy/Grok/OpenCode
                // JSONL) update in place instead of minting a duplicate `ses_ext_*` row.
                summary.id.clone_from(&sid);
                let payload = ExternalSessionUpsert::from_summary(&summary);
                if let Err(err) = db.upsert_external_session(&payload) {
                    warn!(
                        session_id = %sid,
                        error = %err,
                        "on-demand external session refresh failed to upsert"
                    );
                }
            }
        })
        .await;
    }

    /// Cleanly terminates all active native PTY and notebook kernel processes synchronously.
    pub fn shutdown(&self) {
        self.inner.pty.shutdown_all();
        self.inner.notebooks.shutdown_all();
    }

    /// Gracefully shuts down mobile bots, active session drains, MCP subprocesses, notebooks, and PTYs.
    pub async fn shutdown_async(&self) {
        if let Some(mobile) = &self.inner.mobile {
            mobile.shutdown_all().await;
        }
        if let Some(engine) = &self.inner.engine {
            engine.shutdown().await;
        }
        self.inner.pty.shutdown_all();
        self.inner.notebooks.shutdown_all();
    }

    /// Persistent Jupyter/Python notebook kernel manager.
    #[must_use]
    pub fn notebooks(&self) -> &NotebookKernelManager {
        &self.inner.notebooks
    }
}

/// Discovers local external CLI sessions, skips Pigu-owned child rollouts, upserts canonical
/// metadata + messages into `db`, cleans Windows `\\?\` verbatim paths, and heals any rows
/// previously damaged by `v1.2.0`.
pub fn run_external_sync_and_repair(
    db: &PiguDb,
    home_dir: &Path,
    legacy_db_path: Option<&Path>,
) -> pigu_pty::HostResult<ExternalSyncReport> {
    run_external_sync_internal(db, home_dir, legacy_db_path, true, None)
}

fn run_external_sync_internal(
    db: &PiguDb,
    home_dir: &Path,
    legacy_db_path: Option<&Path>,
    run_startup_repairs: bool,
    fingerprints: Option<&Arc<Mutex<HashMap<String, SyncedSessionFingerprint>>>>,
) -> pigu_pty::HostResult<ExternalSyncReport> {
    let started = Instant::now();
    if run_startup_repairs {
        match db.repair_windows_verbatim_paths() {
            Ok(repaired) if repaired > 0 => {
                info!(
                    repaired,
                    "cleaned Windows verbatim path prefixes in pigu.db"
                );
            }
            Ok(_) => {}
            Err(err) => {
                warn!(error = %err, "Windows verbatim path cleanup encountered an error");
            }
        }
    }

    let discovered = discover_external_sessions(home_dir)?;
    let tombstones = ExternalTombstones::load(home_dir);
    let (owned_ids, owned_paths) = db.list_owned_external_child_refs().unwrap_or_default();

    let mut valid_ids = HashSet::with_capacity(discovered.len());
    let mut upserted = 0_usize;
    let mut skipped = 0_usize;

    for summary in &discovered {
        let owns_external_id = !summary.external_id.is_empty()
            && owned_ids.contains(&make_external_session_id(
                summary.source,
                &summary.external_id,
            ));
        if owned_ids.contains(&summary.id)
            || owns_external_id
            || (!summary.file_path.is_empty() && owned_paths.contains(&summary.file_path))
            || tombstones.is_tombstoned(&summary.id, &summary.cwd, summary.updated_at)
        {
            skipped += 1;
            continue;
        }
        valid_ids.insert(summary.id.clone());

        let fp = SyncedSessionFingerprint {
            updated_at: summary.updated_at,
            file_size: summary.file_size,
            entry_count: summary.entries.len(),
            cwd: summary.cwd.clone(),
            title: summary.title.clone(),
        };
        if !run_startup_repairs
            && let Some(cache) = fingerprints
            && let Ok(guard) = cache.lock()
            && guard.get(&summary.id).is_some_and(|prev| *prev == fp)
        {
            skipped += 1;
            continue;
        }

        let payload = ExternalSessionUpsert::from_summary(summary);
        match db.upsert_external_session(&payload) {
            Ok(true) => {
                upserted += 1;
                if let Some(cache) = fingerprints
                    && let Ok(mut guard) = cache.lock()
                {
                    guard.insert(summary.id.clone(), fp);
                }
            }
            Ok(false) => {
                skipped += 1;
                if let Some(cache) = fingerprints
                    && let Ok(mut guard) = cache.lock()
                {
                    guard.insert(summary.id.clone(), fp);
                }
            }
            Err(err) => {
                warn!(
                    session_id = %summary.id,
                    source = %summary.source.as_str(),
                    error = %err,
                    "failed to upsert discovered external session"
                );
                skipped += 1;
            }
        }
    }

    if run_startup_repairs || upserted > 0 {
        match db.prune_owned_external_duplicate_sessions(&owned_ids, &owned_paths) {
            Ok(pruned) if !pruned.is_empty() => {
                info!(
                    pruned = pruned.len(),
                    "pruned duplicate external CLI sessions owned by Pigu sessions"
                );
            }
            Ok(_) => {}
            Err(err) => {
                warn!(
                    error = %err,
                    "owned external session duplicate cleanup encountered an error"
                );
            }
        }
    }

    if run_startup_repairs {
        match db.repair_v120_corrupted_external_sessions(&valid_ids, legacy_db_path) {
            Ok(repair)
                if repair.deleted_ghosts > 0
                    || repair.repaired_rows > 0
                    || repair.cleaned_projects > 0 =>
            {
                info!(
                    deleted_ghosts = repair.deleted_ghosts,
                    repaired_rows = repair.repaired_rows,
                    cleaned_projects = repair.cleaned_projects,
                    "healed v1.2.0 corrupted external session rows"
                );
            }
            Ok(_) => {}
            Err(err) => {
                warn!(error = %err, "v1.2.0 external session self-healing pass encountered an error");
            }
        }
    }

    Ok(ExternalSyncReport {
        discovered: discovered.len(),
        upserted,
        skipped,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    })
}

fn extract_active_db_credentials(db: &PiguDb) -> Vec<(String, String, Option<String>)> {
    let Ok(rows) = db.list_credentials() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (cred, active) in rows {
        if !active {
            continue;
        }
        let Some(integration_id) = cred.integration_id.filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&cred.value) {
            let key = parsed
                .get("key")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned();
            let base_url = parsed
                .get("metadata")
                .and_then(|m| m.get("baseURL").or_else(|| m.get("baseUrl")))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            if !key.is_empty() {
                out.push((integration_id, key, base_url));
            }
        } else if !cred.value.trim().is_empty() {
            out.push((integration_id, cred.value.trim().to_owned(), None));
        }
    }
    out
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}
