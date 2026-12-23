use crate::runtime::AgentRuntime;
use chrono::{DateTime, Local, Timelike, Utc};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tracing::{info, warn};

pub(crate) fn spawn_wiki_librarian_loop(
    runtime: Arc<AgentRuntime>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        info!("Automatic Wiki Librarian background checker active (30m interval)");
        let mut last_run: Option<DateTime<Utc>> = None;
        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(1800)) => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                    let mem_cfg = runtime.memory_config();
                    if !mem_cfg.auto_librarian_enabled {
                        continue;
                    }
                    if last_run.is_some_and(|prev| (Utc::now() - prev).num_hours() < 18) {
                        continue;
                    }
                    if matches!(runtime.db.has_active_or_blocked_run_for_agent("jarvis"), Ok(Some(_))) {
                        continue;
                    }
                    let uncompiled = runtime
                        .kb
                        .lint()
                        .map(|r| r.uncompiled_raw_sources.len())
                        .unwrap_or(0);
                    let target_hour = mem_cfg.librarian_hour_local.min(23);
                    let should_run = (uncompiled >= 1 && Local::now().hour() as u8 == target_hour)
                        || uncompiled >= 4;
                    if !should_run {
                        continue;
                    }
                    info!(
                        uncompiled,
                        target_hour,
                        "Firing Automatic Wiki Librarian sweep"
                    );
                    match runtime.trigger_wiki_librarian("wiki_librarian").await {
                        Ok(resp) if resp.triggered => {
                            last_run = Some(Utc::now());
                        }
                        Ok(_) => {}
                        Err(err) => {
                            warn!(%err, "Automatic Wiki Librarian run failed");
                        }
                    }
                }
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
            }
        }
    });
}
