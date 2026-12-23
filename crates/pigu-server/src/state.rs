//! Shared state and configuration for `pigu-server`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use pigu_core::{SessionEngine, SessionEngineConfig};
use pigu_db::{ExternalSessionUpsert, OpenOptions, PiguDb, PiguPaths};
use pigu_mobile::{MobileManager, MobileManagerConfig};
use pigu_providers::ProviderRegistry;
use pigu_pty::external::discover_external_sessions;
use pigu_pty::memory::{MemoryStore, MemoryStoreConfig};
use pigu_pty::pty::{PtyManager, TicketStore};
use pigu_pty::skill::SkillDiscoveryConfig;
use pigu_schema::session::ExternalSyncReport;
use pigu_swarm::{RemoteServerRegistry, SubagentManager, SwarmManager};
use pigu_tools::McpManager;
use tracing::{info, warn};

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
    tickets: TicketStore,
    memory: MemoryStore,
    skill_config: SkillDiscoveryConfig,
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
                tickets: TicketStore::new(),
                memory,
                skill_config,
            }),
        }
    }

    /// Creates full standalone server state backed by `db` and auto-loaded providers + MCP manager.
    #[must_use]
    pub fn with_db(config: PiguServerConfig, db: PiguDb) -> Self {
        let providers = ProviderRegistry::load(&config.home_dir, &config.config_dir);
        Self::with_engine_parts(config, db, providers, McpManager::new(), false)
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
                tickets: TicketStore::new(),
                memory,
                skill_config,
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

    /// Spawns a background scan syncing local Antigravity / Codex / Claude / DSH / Pi sessions into `pigu.db`.
    pub fn spawn_startup_external_sync(&self) {
        let Some(db) = self.inner.db.clone() else {
            return;
        };
        let home_dir = self.inner.config.home_dir.clone();
        let legacy_db = PiguPaths::resolve().legacy_db_path;
        tokio::task::spawn_blocking(move || {
            match run_external_sync_and_repair(&db, &home_dir, legacy_db.as_deref()) {
                Ok(report) => {
                    info!(
                        discovered = report.discovered,
                        upserted = report.upserted,
                        skipped = report.skipped,
                        duration_ms = report.duration_ms,
                        "startup external session sync completed"
                    );
                }
                Err(err) => {
                    warn!(error = %err, "startup external session sync failed");
                }
            }
        });
    }

    /// Cleanly terminates all active native PTY processes synchronously.
    pub fn shutdown(&self) {
        self.inner.pty.shutdown_all();
    }

    /// Gracefully shuts down mobile bots, active session drains, MCP subprocesses, and PTYs.
    pub async fn shutdown_async(&self) {
        if let Some(mobile) = &self.inner.mobile {
            mobile.shutdown_all().await;
        }
        if let Some(engine) = &self.inner.engine {
            engine.shutdown().await;
        }
        self.inner.pty.shutdown_all();
    }
}

/// Discovers local external CLI sessions, skips Pigu-owned child rollouts, upserts canonical
/// metadata + messages into `db`, and heals any rows previously damaged by `v1.2.0`.
pub fn run_external_sync_and_repair(
    db: &PiguDb,
    home_dir: &Path,
    legacy_db_path: Option<&Path>,
) -> pigu_pty::HostResult<ExternalSyncReport> {
    let started = Instant::now();
    let discovered = discover_external_sessions(home_dir)?;
    let (owned_ids, owned_paths) = db.list_owned_external_child_refs().unwrap_or_default();

    let mut valid_ids = HashSet::with_capacity(discovered.len());
    let mut upserted = 0_usize;
    let mut skipped = 0_usize;

    for summary in &discovered {
        if owned_ids.contains(&summary.id)
            || (!summary.file_path.is_empty() && owned_paths.contains(&summary.file_path))
        {
            skipped += 1;
            continue;
        }
        valid_ids.insert(summary.id.clone());
        let payload = ExternalSessionUpsert::from_summary(summary);
        match db.upsert_external_session(&payload) {
            Ok(true) => upserted += 1,
            Ok(false) | Err(_) => skipped += 1,
        }
    }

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

    Ok(ExternalSyncReport {
        discovered: discovered.len(),
        upserted,
        skipped,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    })
}
