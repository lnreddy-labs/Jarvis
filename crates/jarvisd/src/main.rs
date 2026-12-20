mod api;
mod app_tools;
mod browser;
mod bus;
mod db;
mod harness;
mod mcp_store;
mod notifications;
mod providers;
mod redact;
mod runtime;
mod scheduler;
mod tools;
mod wiki;
mod windows_service;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use jarvis_core::agent::load_agents_from_dir;
use jarvis_core::JarvisConfig;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::watch;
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

fn main() -> Result<()> {
    load_dotenv_if_present(Path::new(".env"));

    let cli = Cli::parse();
    match cli.command.unwrap_or(Commands::Run {
        config: PathBuf::from("jarvis.toml"),
    }) {
        Commands::Run { config } => {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(async move {
                let (shutdown_tx, shutdown_rx) = watch::channel(false);
                tokio::spawn(async move {
                    let _ = tokio::signal::ctrl_c().await;
                    info!("Ctrl+C received; shutting down jarvisd");
                    let _ = shutdown_tx.send(true);
                });
                run_daemon(config, shutdown_rx).await
            })
        }
        Commands::Service { config } => windows_service::run_as_windows_service(config),
    }
}

pub async fn run_daemon(
    config_path: PathBuf,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<()> {
    let cfg = JarvisConfig::load(&config_path)?;

    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(cfg.daemon.log_level.clone()));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();

    let db = Arc::new(db::Database::open(Path::new(&cfg.daemon.db_path))?);
    if let Ok(recovered) = db.recover_orphaned_runs() {
        if recovered > 0 {
            info!(
                recovered,
                "Recovered orphaned in-progress runs from previous daemon session"
            );
        }
    }
    if let Ok(backfilled) = db.backfill_generic_thread_titles() {
        if backfilled > 0 {
            info!(backfilled, "Backfilled descriptive titles for existing generic threads");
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

    let mcp_store = Arc::new(mcp_store::McpStore::load_or_migrate(
        PathBuf::from(&cfg.daemon.mcp_config_path),
        &cfg.mcp_servers,
    )?);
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
    let copilot_harness: Arc<dyn harness::AgentHarness> = Arc::new(
        harness::copilot::CopilotSdkHarness::new(Arc::clone(&live_copilot)),
    );

    let runtime = Arc::new(
        runtime::AgentRuntime::new_with_copilot_cfg(
            cfg.clone(),
            db,
            bus.clone(),
            copilot_harness,
            live_copilot,
            mcp_store,
            kb,
            agents,
        )
        .with_config_path(config_path),
    );

    notifications::NotificationRouter::spawn(
        Arc::clone(&runtime.live_notifications),
        bus,
        shutdown_rx.clone(),
    );

    runtime
        .scheduler
        .start(Arc::clone(&runtime), shutdown_rx.clone());

    let app = api::build_router(runtime);
    let listener = TcpListener::bind(&cfg.daemon.bind_addr)
        .await
        .with_context(|| format!("failed to bind jarvisd to {}", cfg.daemon.bind_addr))?;

    info!(addr = %cfg.daemon.bind_addr, "jarvisd control plane listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let _ = shutdown_rx.changed().await;
        })
        .await?;

    Ok(())
}

/// Minimal zero-dependency .env loader for local Windows dev convenience.
fn load_dotenv_if_present(path: &Path) {
    let Ok(contents) = fs::read_to_string(path) else {
        return;
    };
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((key, val)) = trimmed.split_once('=') {
            let k = key.trim();
            let v = val.trim().trim_matches('"').trim_matches('\'');
            if !k.is_empty() && std::env::var(k).is_err() {
                std::env::set_var(k, v);
            }
        }
    }
}
