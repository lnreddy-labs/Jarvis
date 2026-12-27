mod api;
mod app_tools;
mod attachment_store;
mod browser;
mod bus;
mod continuity;
mod db;
mod execution;
mod harness;
mod mcp_store;
mod missions;
mod notifications;
mod policy;
mod providers;
mod redact;
mod relay_transport;
mod scheduler;
mod secrets;
mod state;
mod teams_webhook;
mod voice;
mod wiki;
mod windows_service;
mod workforce;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use jarvis_core::agent::load_agents_from_dir;
use jarvis_core::JarvisConfig;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};
use tracing::info;
use tracing_subscriber::EnvFilter;

#[derive(Parser, Debug)]
#[command(name = "jarvisd", version, about = "Jarvis Personal AI Harness Daemon")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Run jarvisd in foreground CLI mode
    Run {
        #[arg(short, long, default_value = "jarvis.toml")]
        config: PathBuf,
    },
    /// Run jarvisd as a Windows Service (invoked by Windows SCM)
    Service {
        #[arg(short, long, default_value = "jarvis.toml")]
        config: PathBuf,
    },
}

async fn wait_for_shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
        info!("Ctrl+C received; shutting down jarvisd");
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sigterm) => {
                sigterm.recv().await;
                info!("SIGTERM received; shutting down jarvisd");
            }
            Err(err) => {
                tracing::warn!(%err, "Failed to install Unix SIGTERM handler");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command.unwrap_or(Commands::Run {
        config: PathBuf::from("jarvis.toml"),
    }) {
        Commands::Run { config } => {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(async move {
                let (shutdown_tx, shutdown_rx) = watch::channel(false);
                tokio::spawn(async move {
                    wait_for_shutdown_signal().await;
                    let _ = shutdown_tx.send(true);
                });
                run_daemon(config, shutdown_rx).await
            })
        }
        Commands::Service { config } => {
            windows_service::run_as_windows_service(move |shutdown_rx, ready_tx| {
                run_daemon_with_readiness(config, shutdown_rx, Some(ready_tx))
            })
        }
    }
}

pub async fn run_daemon(
    config_path: PathBuf,
    shutdown_rx: watch::Receiver<bool>,
) -> Result<()> {
    run_daemon_with_readiness(config_path, shutdown_rx, None).await
}

pub async fn run_daemon_with_readiness(
    config_path: PathBuf,
    shutdown_rx: watch::Receiver<bool>,
    ready_tx: Option<oneshot::Sender<()>>,
) -> Result<()> {
    // Load raw config first so configured secret env var names are known BEFORE reading `.env`.
    let raw_cfg = JarvisConfig::load_raw(&config_path).unwrap_or_default();
    let extra_secret_keys = secrets::collect_configured_secret_names(&raw_cfg);
    let dotenv_path = resolve_dotenv_path(&config_path);
    // Isolate all sensitive keys from `.env` inside SecretStore (never call std::env::set_var for secrets).
    let isolated_dotenv_secrets =
        secrets::load_non_sensitive_dotenv(&dotenv_path, &extra_secret_keys);

    let cfg = JarvisConfig::load(&config_path)?;

    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(cfg.daemon.log_level.clone()));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();

    let db = Arc::new(db::Database::open(Path::new(&cfg.daemon.db_path))?);
    let secret_store = Arc::new(secrets::SecretStore::open(
        Arc::clone(&db),
        &cfg,
        dotenv_path,
        isolated_dotenv_secrets,
    ));

    // Refuse non-loopback binds without a configured API token before starting background loops.
    let api_token = secret_store.get(&cfg.security.api_token_env);
    api::validate_bind_auth_config(&cfg.daemon.bind_addr, api_token.as_deref())?;

    if let Ok(backfilled) = db.backfill_generic_thread_titles() {
        if backfilled > 0 {
            info!(
                backfilled,
                "Backfilled descriptive titles for existing generic threads"
            );
        }
    }
    let bus = Arc::new(bus::EventBus::with_redaction(
        db.clone(),
        cfg.guardrails.max_event_hops,
        cfg.security.redact_secrets_in_logs,
    ));

    let agents = load_agents_from_dir(Path::new(&cfg.daemon.agents_dir))?;
    info!(count = agents.len(), dir = %cfg.daemon.agents_dir, "Loaded AGENT.md definitions");

    let default_workdir = std::env::current_dir()
        .ok()
        .map(|p| p.to_string_lossy().to_string());

    let mcp_store = Arc::new(
        mcp_store::McpStore::load_or_migrate(
            PathBuf::from(&cfg.daemon.mcp_config_path),
            &cfg.mcp_servers,
        )?
        .with_secrets(Arc::clone(&secret_store)),
    );
    let kb = Arc::new(wiki::KnowledgeBase::open(PathBuf::from(
        &cfg.daemon.knowledge_dir,
    ))?);
    info!(
        mcp_config = %mcp_store.config_path_display(),
        knowledge_dir = %kb.root_dir_display(),
        "Initialized MCP JSON store and Personal Knowledge Base (LLM Wiki)"
    );

    let default_mcp_servers = mcp_store.default_enabled_names();

    // Ensure the primary interactive Jarvis session has a default workspace thread ready
    if let Some(primary) = agents.iter().find(|a| a.meta.id == "jarvis") {
        let _ = db.get_or_create_default_thread_with_defaults(
            &primary.meta.id,
            "New thread",
            default_workdir.as_deref(),
            &default_mcp_servers,
        );
    }

    let live_copilot = Arc::new(std::sync::RwLock::new(cfg.providers.copilot.clone()));
    let live_copilot_auth = Arc::new(std::sync::RwLock::new(None));
    let copilot_harness: Arc<dyn harness::AgentHarness> = Arc::new(
        harness::copilot::CopilotSdkHarness::new(
            Arc::clone(&live_copilot),
            Arc::clone(&secret_store),
        ),
    );
    let providers = Arc::new(providers::ProviderRegistry::from_config(
        &cfg.providers,
        Arc::clone(&live_copilot),
        Arc::clone(&live_copilot_auth),
        Arc::clone(&copilot_harness),
        Arc::clone(&secret_store),
    ));
    let policy: Arc<dyn policy::PolicyEngine> = Arc::new(
        policy::DefaultPolicyEngine::new(Arc::clone(&db), Arc::clone(&mcp_store))
            .with_kb_root_dir(kb.root_dir().to_path_buf()),
    );
    let live_memory = Arc::new(std::sync::RwLock::new(cfg.memory.clone()));
    let continuity: Arc<dyn continuity::ContinuityPort> =
        Arc::new(continuity::DefaultContinuityEngine::new(
            Arc::clone(&db),
            Arc::clone(&bus) as Arc<dyn continuity::ContinuityEventPublisher>,
            Arc::clone(&kb) as Arc<dyn continuity::ContinuityWikiPort>,
            Arc::new(state::MeteredContinuityLlmAdapter::new(
                Arc::clone(&providers),
                Arc::clone(&db),
            )) as Arc<dyn continuity::ContinuityLlmPort>,
            Arc::clone(&live_memory),
        ));

    let runtime = Arc::new(
        state::AgentRuntime::new_with_services(
            cfg.clone(),
            db,
            bus.clone(),
            providers,
            copilot_harness,
            policy,
            continuity,
            live_copilot,
            live_copilot_auth,
            live_memory,
            mcp_store,
            Arc::clone(&secret_store),
            kb,
            agents,
        )
        .with_config_path(config_path)
        .with_shutdown_rx(shutdown_rx.clone()),
    );
    runtime.register_tool_executor(Arc::new(app_tools::AppToolRegistry::new(Arc::clone(
        &runtime,
    ))));
    let scheduler = Arc::new(scheduler::SchedulerManager::new());
    runtime.register_scheduler(Arc::clone(&scheduler) as Arc<dyn state::SchedulerPort>);

    // 1. Run deterministic DB boot recovery and orphaned swarm cleanup BEFORE starting
    //    the scheduler so startup triggers never race with orphan recovery.
    let recovery_report = missions::recovery::sweep_interrupted_state_on_boot(&runtime)
        .context("failed to recover interrupted execution state on boot")?;
    missions::swarm::recover_orphaned_swarms_on_startup(&runtime);

    // 2. Spawn NotificationRouter BEFORE publishing `MissionRecovered` events so the
    //    durable subscriber is attached and alerts are never missed on boot.
    notifications::NotificationRouter::spawn(
        Arc::clone(&runtime.live_notifications),
        bus,
        secret_store,
        Arc::clone(&runtime.policy),
        shutdown_rx.clone(),
    );
    missions::recovery::emit_recovery_events(&runtime, &recovery_report);

    if !recovery_report.recovered_missions.is_empty()
        || recovery_report.recovered_runs > 0
        || recovery_report.expired_approvals > 0
        || recovery_report.dismissed_clarifications > 0
    {
        info!(
            recovered_missions = recovery_report.recovered_missions.len(),
            recovered_runs = recovery_report.recovered_runs,
            expired_approvals = recovery_report.expired_approvals,
            dismissed_clarifications = recovery_report.dismissed_clarifications,
            "Recovered interrupted missions, runs, and zombie gates from previous daemon session"
        );
    }

    api::relay::spawn_telegram_poller(Arc::clone(&runtime), shutdown_rx.clone());

    scheduler.start(Arc::clone(&runtime), shutdown_rx.clone());

    missions::swarm::spawn_swarm_watchdog(Arc::clone(&runtime), shutdown_rx.clone());

    let app = api::build_router(Arc::clone(&runtime));
    let listener = TcpListener::bind(&cfg.daemon.bind_addr)
        .await
        .with_context(|| format!("failed to bind jarvisd to {}", cfg.daemon.bind_addr))?;

    if let Some(tx) = ready_tx {
        let _ = tx.send(());
    }

    info!(addr = %cfg.daemon.bind_addr, "jarvisd control plane listening");

    let mut serve_shutdown_rx = shutdown_rx.clone();
    let serve_result = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            if *serve_shutdown_rx.borrow() {
                return;
            }
            let _ = serve_shutdown_rx.changed().await;
        })
        .await;

    info!("HTTP control plane drained; shutting down Jarvis runtime resources");
    if tokio::time::timeout(std::time::Duration::from_secs(5), runtime.shutdown())
        .await
        .is_err()
    {
        tracing::warn!("Graceful runtime shutdown exceeded 5s timeout");
    }

    serve_result?;
    Ok(())
}

/// Resolves the `.env` file path relative to `config_path` (for Windows Service compatibility),
/// falling back to `./.env` in the current working directory.
fn resolve_dotenv_path(config_path: &Path) -> PathBuf {
    if let Some(parent) = config_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let candidate = parent.join(".env");
        if candidate.exists() || !Path::new(".env").exists() {
            return candidate;
        }
    }
    PathBuf::from(".env")
}
