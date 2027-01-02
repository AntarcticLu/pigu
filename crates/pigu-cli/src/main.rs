//! Pure Pigu standalone Rust CLI (`pigu`).

mod rpc;
mod service;

use std::io::{Read as _, Write as _};
use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use pigu_core::{SessionEngine, SessionEngineConfig};
use pigu_db::{MigrationOutcome, OpenOptions, PiguDb, PiguPaths};
use pigu_mobile::{MobileManager, MobileManagerConfig};
use pigu_providers::ProviderRegistry;
use pigu_pty::skill::{SkillDiscoveryConfig, discover_skills};
use pigu_schema::api::LocationRef;
use pigu_schema::event::event_types;
use pigu_schema::mobile::ImportRobotPayload;
use pigu_schema::provider::ModelRef;
use pigu_schema::session::{SessionCreateInput, SessionPromptInput, ToolProfile};
use pigu_server::state::run_external_sync_and_repair;
use pigu_server::{PiguServerConfig, PiguServerState};
use pigu_swarm::{RemoteServerRegistry, SubagentManager, SwarmManager};
use pigu_tools::McpManager;
use tokio::net::TcpListener;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[derive(Parser, Debug)]
#[command(
    name = "pigu",
    version,
    about = "Pigu pure-Rust AI workspace engine and headless server"
)]
struct Cli {
    /// Override log verbosity (`trace`, `debug`, `info`, `warn`, `error`).
    #[arg(long, global = true, value_name = "LEVEL")]
    log_level: Option<String>,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Start the standalone Pigu HTTP/WebSocket/SSE backend server.
    Serve {
        /// Bind hostname (default: 127.0.0.1).
        #[arg(long, default_value = "127.0.0.1")]
        hostname: String,
        /// Bind port (0 selects an ephemeral loopback port).
        #[arg(long, default_value_t = 4096)]
        port: u16,
        /// Optional HTTP Basic Auth password (also read from `PIGU_SERVER_PASSWORD`).
        #[arg(long, env = "PIGU_SERVER_PASSWORD")]
        password: Option<String>,
        /// Override Pigu data directory.
        #[arg(long, env = "PIGU_DATA_DIR")]
        data_dir: Option<PathBuf>,
        /// Override Pigu configuration directory (keeps host `~/.config/pigu` untouched).
        #[arg(long, env = "PIGU_CONFIG_DIR")]
        config_dir: Option<PathBuf>,
        /// Automatically approve all tool permission prompts (headless SDK / automation mode).
        #[arg(long, env = "PIGU_AUTO_APPROVE")]
        auto_approve: bool,
        /// Default/ceiling tool security profile (`full`, `chat`, or `none`).
        #[arg(long, env = "PIGU_TOOL_PROFILE", default_value = "full")]
        tool_profile: String,
        /// Optional default multi-tenant isolation namespace applied to sessions and memory.
        #[arg(long, env = "PIGU_NAMESPACE")]
        namespace: Option<String>,
    },
    /// Start a full-duplex stdio JSON-RPC 2.0 session server for cross-language SDKs (no TCP port).
    Rpc {
        /// Workspace directory (defaults to current working directory).
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Override Pigu data directory.
        #[arg(long, env = "PIGU_DATA_DIR")]
        data_dir: Option<PathBuf>,
        /// Override Pigu configuration directory (keeps host `~/.config/pigu` untouched).
        #[arg(long, env = "PIGU_CONFIG_DIR")]
        config_dir: Option<PathBuf>,
        /// Automatically approve all tool permission prompts.
        #[arg(short = 'y', long, env = "PIGU_AUTO_APPROVE")]
        auto_approve: bool,
        /// Default/ceiling tool security profile (`full`, `chat`, or `none`).
        #[arg(long, env = "PIGU_TOOL_PROFILE", default_value = "full")]
        tool_profile: String,
        /// Optional default multi-tenant isolation namespace applied to sessions and memory.
        #[arg(long, env = "PIGU_NAMESPACE")]
        namespace: Option<String>,
    },
    /// Manage the background Pigu daemon (`status`, `start`, `stop`, `restart`, `get`).
    Service {
        #[command(subcommand)]
        action: ServiceCommands,
    },
    /// Run a single prompt directly through the pure-Rust Pigu agent runtime.
    Run {
        /// Prompt text to send to the agent (omit or pass `-` to read from stdin).
        prompt: Option<String>,
        /// Optional `provider/model` override (e.g. `pigutoken/claude-sonnet-4-6`, `codex/default`).
        #[arg(short, long)]
        model: Option<String>,
        /// Optional agent override (`pigu`, `build`, `plan`, `explore`, or custom agent ID).
        #[arg(short, long)]
        agent: Option<String>,
        /// Existing session ID to continue instead of creating a new session.
        #[arg(short, long)]
        session: Option<String>,
        /// Optional custom system prompt addendum injected into the session.
        #[arg(long)]
        system: Option<String>,
        /// Workspace directory (defaults to current directory).
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Override Pigu data directory.
        #[arg(long, env = "PIGU_DATA_DIR")]
        data_dir: Option<PathBuf>,
        /// Emit machine-readable NDJSON event stream to stdout (logs routed to stderr).
        #[arg(long)]
        json: bool,
        /// Automatically approve tool permission prompts in headless mode.
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// List configured cloud providers and detected local native CLI engines.
    Providers {
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Inspect or migrate the Pigu SQLite database (`~/.local/share/pigu/pigu.db`).
    Db {
        #[command(subcommand)]
        action: DbCommands,
    },
    /// Discover and synchronize external native CLI sessions into `pigu.db`.
    External {
        #[command(subcommand)]
        action: ExternalCommands,
    },
    /// Inspect discovered Pigu and agent skills for a directory.
    Skills {
        /// Workspace directory to inspect (defaults to current working directory).
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    #[command(
        about = "Manage Pigu 5-platform mobile remote bots (Feishu, Weixin, DingTalk, WeCom, QQBot)"
    )]
    Robots {
        #[command(subcommand)]
        action: RobotCommands,
    },
    /// Internal stdio-to-HTTP MCP bridge shim used by stdio-only local CLIs (such as `agy`).
    #[command(hide = true, name = "mcp-bridge")]
    McpBridge,
}

#[derive(Subcommand, Debug)]
enum RobotCommands {
    /// List configured mobile remote bots.
    List {
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Import a mobile bot from an `AL-ROBOT-1` or legacy `AL-FEISHU-1` migration code.
    Import {
        /// Migration code string.
        code: String,
    },
}

#[derive(Subcommand, Debug)]
enum ServiceCommands {
    /// Print the active daemon URL or `stopped`.
    Status,
    /// Start the detached background Pigu server daemon.
    Start {
        /// Bind hostname (default: 127.0.0.1).
        #[arg(long, default_value = "127.0.0.1")]
        hostname: String,
        /// Optional explicit port (defaults to an ephemeral loopback port).
        #[arg(long)]
        port: Option<u16>,
        /// Override Pigu data directory.
        #[arg(long, env = "PIGU_DATA_DIR")]
        data_dir: Option<PathBuf>,
    },
    /// Stop the background Pigu server daemon.
    Stop,
    /// Restart the background Pigu server daemon.
    Restart {
        /// Bind hostname (default: 127.0.0.1).
        #[arg(long, default_value = "127.0.0.1")]
        hostname: String,
        /// Optional explicit port (defaults to an ephemeral loopback port).
        #[arg(long)]
        port: Option<u16>,
        /// Override Pigu data directory.
        #[arg(long, env = "PIGU_DATA_DIR")]
        data_dir: Option<PathBuf>,
    },
    /// Print one field (`password`, `url`, `pid`, `version`) from the active daemon registration.
    Get {
        /// Field name to read (`password`, `url`, `pid`, `version`).
        field: String,
    },
}

#[derive(Subcommand, Debug, Clone, Copy)]
enum DbCommands {
    /// Show database path, size, row counts, and migration status.
    Status {
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Ensure `pigu.db` is initialized (performing safe one-time migration from legacy DB if present).
    Migrate {
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug, Clone, Copy)]
enum ExternalCommands {
    /// Scan Antigravity, Codex, Claude Code, DSH, and Pi sessions and sync into `pigu.db`.
    Sync {
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let machine_stdout = matches!(
        cli.command,
        Commands::Rpc { .. } | Commands::McpBridge | Commands::Run { json: true, .. }
    );
    let default_level = if machine_stdout { "warn" } else { "info" };
    let filter = match cli.log_level.as_deref().map(str::trim) {
        Some(level) if !level.is_empty() => EnvFilter::new(level.to_ascii_lowercase()),
        _ => EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_level)),
    };
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .with_target(true)
        .try_init();

    match cli.command {
        Commands::Serve {
            hostname,
            port,
            password,
            data_dir,
            config_dir,
            auto_approve,
            tool_profile,
            namespace,
        } => {
            let parsed_profile = ToolProfile::parse_str(&tool_profile).ok_or_else(|| {
                anyhow::anyhow!(
                    "invalid --tool-profile `{tool_profile}` (expected `full`, `chat`, or `none`)"
                )
            })?;
            run_serve(ServeArgs {
                hostname,
                port,
                password,
                data_dir,
                config_dir,
                auto_approve,
                tool_profile: parsed_profile,
                namespace,
            })
            .await
        }
        Commands::Rpc {
            dir,
            data_dir,
            config_dir,
            auto_approve,
            tool_profile,
            namespace,
        } => {
            let parsed_profile = ToolProfile::parse_str(&tool_profile).ok_or_else(|| {
                anyhow::anyhow!(
                    "invalid --tool-profile `{tool_profile}` (expected `full`, `chat`, or `none`)"
                )
            })?;
            rpc::run_rpc(rpc::RpcLaunchArgs {
                dir,
                data_dir,
                config_dir,
                auto_approve,
                tool_profile: parsed_profile,
                namespace,
            })
            .await
        }
        Commands::Service { action } => run_service(action).await,
        Commands::Run {
            prompt,
            model,
            agent,
            session,
            system,
            dir,
            data_dir,
            json,
            yes,
        } => {
            run_prompt(RunPromptArgs {
                prompt,
                model,
                agent,
                session,
                system,
                dir,
                data_dir,
                json,
                yes,
            })
            .await
        }
        Commands::Providers { json } => run_providers(json),
        Commands::Db { action } => run_db(action),
        Commands::External { action } => run_external(action),
        Commands::Skills { dir, json } => run_skills(dir, json),
        Commands::Robots { action } => run_robots(action).await,
        Commands::McpBridge => run_mcp_bridge_stdio().await,
    }
}

struct ServeArgs {
    hostname: String,
    port: u16,
    password: Option<String>,
    data_dir: Option<PathBuf>,
    config_dir: Option<PathBuf>,
    auto_approve: bool,
    tool_profile: ToolProfile,
    namespace: Option<String>,
}

async fn run_serve(args: ServeArgs) -> Result<()> {
    let mut paths = PiguPaths::resolve();
    if let Some(custom_data) = args.data_dir {
        paths.data_dir.clone_from(&custom_data);
        paths.db_path = custom_data.join("pigu.db");
        paths.legacy_db_path = None;
    }
    if let Some(custom_config) = args.config_dir {
        paths.config_dir = custom_config;
    }

    let db = PiguDb::open(&OpenOptions::with_legacy_migration(
        paths.db_path.clone(),
        paths.legacy_db_path.clone(),
    ))?;
    log_migration_outcome(db.migration_outcome());

    let listener = TcpListener::bind((args.hostname.as_str(), args.port)).await?;
    let bound_addr = listener.local_addr()?;
    let listen_url = format!("http://{bound_addr}");

    let resolved_password = args.password.filter(|p| !p.is_empty()).or_else(|| {
        std::env::var("OPENCODE_SERVER_PASSWORD")
            .ok()
            .filter(|p| !p.is_empty())
    });

    let mut config = PiguServerConfig::from_paths(&paths);
    config.advertised_urls = vec![listen_url.clone()];
    config.password = resolved_password;

    let state = PiguServerState::with_db_options(config, db, args.auto_approve);
    if let Some(engine) = state.engine() {
        engine.set_default_tool_profile(args.tool_profile);
        engine.set_default_namespace(args.namespace.as_deref());
    }
    println!("pigu server listening on {listen_url}");

    pigu_server::serve(listener, state, shutdown_signal()).await?;
    Ok(())
}

struct RunPromptArgs {
    prompt: Option<String>,
    model: Option<String>,
    agent: Option<String>,
    session: Option<String>,
    system: Option<String>,
    dir: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    json: bool,
    yes: bool,
}

async fn run_prompt(args: RunPromptArgs) -> Result<()> {
    let prompt_text = match args.prompt.as_deref() {
        Some("-") | None => {
            let mut buf = String::new();
            std::io::stdin().read_to_string(&mut buf)?;
            buf
        }
        Some(text) => text.to_owned(),
    };
    if prompt_text.trim().is_empty() {
        bail!("prompt text is empty");
    }

    let mut paths = PiguPaths::resolve();
    if let Some(custom_data) = args.data_dir {
        paths.data_dir.clone_from(&custom_data);
        paths.db_path = custom_data.join("pigu.db");
        paths.legacy_db_path = None;
    }
    let workspace = match args.dir {
        Some(d) => d,
        None => std::env::current_dir()?,
    };
    let db = PiguDb::open(&OpenOptions::with_legacy_migration(
        paths.db_path.clone(),
        paths.legacy_db_path.clone(),
    ))?;
    let providers = ProviderRegistry::load(&paths.home_dir, &paths.config_dir);
    let engine = SessionEngine::new(
        SessionEngineConfig {
            default_directory: workspace.clone(),
            home_dir: paths.home_dir.clone(),
            config_dir: paths.config_dir.clone(),
            memory_data_dir: paths.data_dir.clone(),
            auto_approve_permissions: args.yes,
            ..SessionEngineConfig::default()
        },
        db,
        providers,
        McpManager::new(),
    );
    let remotes = RemoteServerRegistry::new();
    let subagents = SubagentManager::new(
        engine.clone(),
        remotes.clone(),
        paths.config_dir,
        paths.home_dir,
    );
    let swarms = SwarmManager::new(engine.clone(), remotes, paths.data_dir);
    for tool in subagents.tools() {
        engine.tools().register_tool(tool);
    }
    for tool in swarms.tools() {
        engine.tools().register_tool(tool);
    }

    let model = args.model.and_then(|raw| {
        let (pid, mid) = raw.split_once('/')?;
        Some(ModelRef {
            id: mid.to_owned(),
            provider_id: pid.to_owned(),
            variant: None,
        })
    });

    let session = engine
        .create_session(&SessionCreateInput {
            id: args.session,
            location: Some(LocationRef {
                directory: workspace.display().to_string(),
            }),
            agent: args.agent,
            model,
            system: args.system,
            ..SessionCreateInput::default()
        })
        .await?;

    let mut events = engine.bus().subscribe();
    let sid_filter = session.id.clone();
    let json_mode = args.json;
    if json_mode {
        println!(
            "{}",
            serde_json::json!({
                "type": "session.ready",
                "sessionID": session.id,
                "directory": session.location.directory,
                "agent": session.agent,
                "model": session.model,
            })
        );
    }

    let printer = tokio::spawn(async move {
        let mut printed_any = false;
        let mut accumulated_text = String::new();
        let mut outcome = "succeeded";
        let mut failure_message: Option<String> = None;

        while let Ok(ev) = events.recv().await {
            if ev.data.get("sessionID").and_then(serde_json::Value::as_str)
                != Some(sid_filter.as_str())
            {
                continue;
            }
            if ev.event_type == event_types::SESSION_TEXT_DELTA
                && let Some(delta) = ev.data.get("delta").and_then(serde_json::Value::as_str)
            {
                accumulated_text.push_str(delta);
            }

            if json_mode {
                if let Ok(serialized) = serde_json::to_string(&ev) {
                    println!("{serialized}");
                    let _ = std::io::stdout().flush();
                }
                match ev.event_type.as_str() {
                    event_types::SESSION_EXECUTION_FAILED => {
                        outcome = "failed";
                        failure_message = ev
                            .data
                            .get("error")
                            .and_then(|e| e.get("message"))
                            .and_then(serde_json::Value::as_str)
                            .map(ToOwned::to_owned);
                        break;
                    }
                    event_types::SESSION_EXECUTION_INTERRUPTED => {
                        outcome = "interrupted";
                        break;
                    }
                    event_types::SESSION_EXECUTION_SUCCEEDED => {
                        outcome = "succeeded";
                        break;
                    }
                    _ => {}
                }
                continue;
            }

            match ev.event_type.as_str() {
                event_types::SESSION_TEXT_DELTA => {
                    if let Some(delta) = ev.data.get("delta").and_then(serde_json::Value::as_str) {
                        print!("{delta}");
                        let _ = std::io::stdout().flush();
                        printed_any = true;
                    }
                }
                event_types::SESSION_TOOL_CALLED => {
                    if let Some(name) = ev.data.get("name").and_then(serde_json::Value::as_str) {
                        eprintln!("\n[pigu tool] {name}");
                    }
                }
                event_types::SESSION_EXECUTION_FAILED => {
                    outcome = "failed";
                    if let Some(msg) = ev
                        .data
                        .get("error")
                        .and_then(|e| e.get("message"))
                        .and_then(serde_json::Value::as_str)
                    {
                        failure_message = Some(msg.to_owned());
                        eprintln!("\n[pigu error] {msg}");
                    }
                    break;
                }
                event_types::SESSION_EXECUTION_SUCCEEDED
                | event_types::SESSION_EXECUTION_INTERRUPTED => {
                    if printed_any {
                        println!();
                    }
                    break;
                }
                _ => {}
            }
        }
        (accumulated_text, outcome.to_owned(), failure_message)
    });

    engine
        .prompt(
            &session.id,
            SessionPromptInput {
                text: prompt_text,
                ..SessionPromptInput::default()
            },
        )
        .await?;
    engine.wait(&session.id).await?;
    let (final_text, outcome, failure_message) = printer.await.unwrap_or_default();
    if json_mode {
        let latest = engine.get_session(&session.id).await.ok();
        println!(
            "{}",
            serde_json::json!({
                "type": "run.completed",
                "sessionID": session.id,
                "outcome": outcome,
                "text": final_text,
                "error": failure_message,
                "tokens": latest.as_ref().map(|s| &s.tokens),
                "cost": latest.as_ref().map(|s| s.cost),
            })
        );
    }
    engine.shutdown().await;
    if outcome == "failed" {
        bail!(
            "{}",
            failure_message.unwrap_or_else(|| "session execution failed".to_owned())
        );
    }
    Ok(())
}

fn run_providers(json: bool) -> Result<()> {
    let paths = PiguPaths::resolve();
    let registry = ProviderRegistry::load(&paths.home_dir, &paths.config_dir);
    let providers = registry.list_providers();
    let default_model = registry.default_model();
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "defaultModel": default_model,
                "providers": providers,
            }))?
        );
    } else {
        println!(
            "Default model: {}",
            default_model.map_or_else(
                || "(none configured)".to_owned(),
                |m| format!("{}/{}", m.provider_id, m.id)
            )
        );
        println!("Detected providers ({}):", providers.len());
        for p in providers {
            let extra = p
                .binary_path
                .as_deref()
                .or(p.base_url.as_deref())
                .unwrap_or("-");
            println!(
                "  - {:18} [{:10}] {} model(s) ({extra})",
                p.id,
                p.source,
                p.models.len()
            );
        }
    }
    Ok(())
}

fn run_db(action: DbCommands) -> Result<()> {
    let paths = PiguPaths::resolve();
    let db = PiguDb::open(&OpenOptions::with_legacy_migration(
        paths.db_path,
        paths.legacy_db_path,
    ))?;
    match action {
        DbCommands::Status { json } => {
            let stats = db.stats()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&stats)?);
            } else {
                println!("Pigu DB:     {}", stats.path);
                println!("Size:        {} bytes", stats.size_bytes);
                println!("Projects:    {}", stats.projects);
                println!("Sessions:    {}", stats.sessions);
                println!("Messages:    {}", stats.messages);
                println!("Worktrees:   {}", stats.worktrees);
                if let Some(src) = stats.migrated_from {
                    println!("Migrated:    {src}");
                }
            }
        }
        DbCommands::Migrate { json } => {
            let stats = db.stats()?;
            let outcome_label = match db.migration_outcome() {
                MigrationOutcome::AlreadyPresent { .. } => "already_present",
                MigrationOutcome::MigratedFromLegacy { .. } => "migrated",
                MigrationOutcome::InitializedFresh { .. } => "initialized_fresh",
            };
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "status": outcome_label,
                        "db": stats,
                    }))?
                );
            } else {
                println!("Migration status: {outcome_label} ({})", stats.path);
            }
        }
    }
    Ok(())
}

fn run_external(action: ExternalCommands) -> Result<()> {
    let paths = PiguPaths::resolve();
    let legacy_db = paths.legacy_db_path.clone();
    let db = PiguDb::open(&OpenOptions::with_legacy_migration(
        paths.db_path,
        paths.legacy_db_path,
    ))?;
    match action {
        ExternalCommands::Sync { json } => {
            let report = run_external_sync_and_repair(&db, &paths.home_dir, legacy_db.as_deref())?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Synced external CLI sessions: discovered={}, upserted={}, skipped={} ({} ms)",
                    report.discovered, report.upserted, report.skipped, report.duration_ms
                );
            }
        }
    }
    Ok(())
}

fn run_skills(dir: Option<PathBuf>, json: bool) -> Result<()> {
    let paths = PiguPaths::resolve();
    let target = match dir {
        Some(d) => d,
        None => std::env::current_dir()?,
    };
    let skills = discover_skills(
        &target,
        &SkillDiscoveryConfig {
            home_dir: paths.home_dir,
            config_dir: paths.config_dir,
        },
    )?;
    if json {
        println!("{}", serde_json::to_string_pretty(&skills)?);
    } else {
        println!(
            "Discovered {} skills for {}:",
            skills.len(),
            target.display()
        );
        for skill in skills {
            println!("  - {} ({})", skill.id, skill.path);
        }
    }
    Ok(())
}

async fn run_robots(action: RobotCommands) -> Result<()> {
    let paths = PiguPaths::resolve();
    let db = PiguDb::open(&OpenOptions::with_legacy_migration(
        paths.db_path.clone(),
        paths.legacy_db_path.clone(),
    ))?;
    let providers = ProviderRegistry::empty();
    let workspace = std::env::current_dir().unwrap_or_else(|_| paths.home_dir.clone());
    let engine = SessionEngine::new(
        SessionEngineConfig {
            default_directory: workspace.clone(),
            home_dir: paths.home_dir.clone(),
            config_dir: paths.config_dir,
            memory_data_dir: paths.data_dir.clone(),
            auto_approve_permissions: false,
            ..SessionEngineConfig::default()
        },
        db,
        providers,
        McpManager::new(),
    );
    let mobile = MobileManager::new(
        MobileManagerConfig {
            data_dir: paths.data_dir,
            legacy_data_dir: paths.legacy_data_dir,
            legacy_config_dir: Some(paths.home_dir.join(".config").join("opencode")),
            default_directory: workspace,
            auto_connect: false,
        },
        engine,
        RemoteServerRegistry::new(),
    );
    match action {
        RobotCommands::List { json } => {
            let robots = mobile.list_robots().await;
            if json {
                println!("{}", serde_json::to_string_pretty(&robots)?);
            } else if robots.is_empty() {
                println!("No Pigu mobile robots configured.");
            } else {
                for r in robots {
                    println!(
                        "  - {} [{}] ({}) enabled={} code={}",
                        r.config.name,
                        r.config.platform.as_str(),
                        r.config.id,
                        r.config.enabled,
                        r.short_code
                    );
                }
            }
        }
        RobotCommands::Import { code } => {
            let imported = mobile.import_robot(&ImportRobotPayload { code }).await?;
            println!(
                "Imported {} [{}] ({})",
                imported.config.name,
                imported.config.platform.as_str(),
                imported.config.id
            );
        }
    }
    mobile.shutdown_all().await;
    Ok(())
}

async fn run_service(action: ServiceCommands) -> Result<()> {
    let dir = service::state_dir();
    match action {
        ServiceCommands::Status => {
            if let Some(reg) = service::active_registration(&dir).await {
                println!("{}", reg.url);
            } else {
                println!("stopped");
            }
        }
        ServiceCommands::Start {
            hostname,
            port,
            data_dir,
        } => {
            let reg = service::start_daemon(&dir, &hostname, port, data_dir.as_deref()).await?;
            println!("{}", reg.url);
        }
        ServiceCommands::Stop => {
            let _ = service::stop_daemon(&dir).await;
            println!("stopped");
        }
        ServiceCommands::Restart {
            hostname,
            port,
            data_dir,
        } => {
            let _ = service::stop_daemon(&dir).await;
            let reg = service::start_daemon(&dir, &hostname, port, data_dir.as_deref()).await?;
            println!("{}", reg.url);
        }
        ServiceCommands::Get { field } => {
            let Some(reg) = service::active_registration(&dir).await else {
                bail!("pigu service is not running");
            };
            match field.trim().to_ascii_lowercase().as_str() {
                "password" => println!("{}", reg.password),
                "url" => println!("{}", reg.url),
                "pid" => println!("{}", reg.pid),
                "version" => println!("{}", reg.version),
                other => {
                    bail!("unknown service field `{other}` (expected password|url|pid|version)")
                }
            }
        }
    }
    Ok(())
}

fn log_migration_outcome(outcome: &MigrationOutcome) {
    match outcome {
        MigrationOutcome::AlreadyPresent { target } => {
            info!(path = %target.display(), "opened existing pigu.db");
        }
        MigrationOutcome::MigratedFromLegacy {
            source,
            target,
            bytes,
        } => {
            info!(
                source = %source.display(),
                target = %target.display(),
                bytes,
                "migrated legacy database into pigu.db"
            );
        }
        MigrationOutcome::InitializedFresh { target } => {
            info!(path = %target.display(), "initialized fresh pigu.db");
        }
    }
}

async fn run_mcp_bridge_stdio() -> Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let url = std::env::var("PIGU_MCP_URL").unwrap_or_default();
    let client = reqwest::Client::new();
    let mut reader = BufReader::new(tokio::io::stdin());
    let mut stdout = tokio::io::stdout();
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if url.is_empty() {
            if let Ok(req) = serde_json::from_str::<serde_json::Value>(trimmed)
                && let Some(id) = req.get("id")
            {
                let err = serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32000, "message": "PIGU_MCP_URL is not set" }
                });
                stdout.write_all(err.to_string().as_bytes()).await?;
                stdout.write_all(b"\n").await?;
                stdout.flush().await?;
            }
            continue;
        }
        let resp = client
            .post(&url)
            .header("content-type", "application/json")
            .body(trimmed.to_owned())
            .send()
            .await;
        match resp {
            Ok(res) => {
                let text = res.text().await.unwrap_or_default();
                let clean = text.trim();
                if !clean.is_empty() {
                    stdout.write_all(clean.as_bytes()).await?;
                    stdout.write_all(b"\n").await?;
                    stdout.flush().await?;
                }
            }
            Err(err) => {
                if let Ok(req) = serde_json::from_str::<serde_json::Value>(trimmed)
                    && let Some(id) = req.get("id")
                {
                    let body = serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32000, "message": format!("Pigu MCP bridge request failed: {err}") }
                    });
                    stdout.write_all(body.to_string().as_bytes()).await?;
                    stdout.write_all(b"\n").await?;
                    stdout.flush().await?;
                }
            }
        }
    }
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    info!("received shutdown signal; stopping pigu server");
}
