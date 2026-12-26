use crate::db::Database;
use crate::state::AgentRuntime;
use chrono::{DateTime, Local, Timelike, Utc};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tracing::{info, warn};

pub(crate) const LIBRARIAN_MEMORY_SCOPE: &str = "system";
pub(crate) const LIBRARIAN_LAST_RUN_KEY: &str = "scheduler.librarian.last_run_at";
pub(crate) const LIBRARIAN_LAST_WIKI_SYNC_KEY: &str =
    "scheduler.librarian.last_continuity_wiki_sync_at";
pub(crate) const LIBRARIAN_INITIAL_DELAY_SECS: u64 = 60;
const LIBRARIAN_CHECK_INTERVAL_SECS: u64 = 1800;

pub(crate) fn load_persisted_timestamp(db: &Database, key: &str) -> Option<DateTime<Utc>> {
    db.search_memories(key, Some(LIBRARIAN_MEMORY_SCOPE), 20)
        .ok()?
        .into_iter()
        .find(|rec| rec.scope == LIBRARIAN_MEMORY_SCOPE && rec.key == key)
        .and_then(|rec| DateTime::parse_from_rfc3339(rec.value.trim()).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

pub(crate) fn persist_timestamp(db: &Database, key: &str, ts: DateTime<Utc>) {
    if let Err(err) = db.upsert_memory_record(LIBRARIAN_MEMORY_SCOPE, key, &ts.to_rfc3339()) {
        warn!(key, %err, "Failed to persist Wiki Librarian timestamp in SQLite");
    }
}

pub(crate) async fn run_wiki_librarian_tick(
    runtime: &Arc<AgentRuntime>,
    last_run: &mut Option<DateTime<Utc>>,
    last_continuity_wiki_sync: &mut Option<DateTime<Utc>>,
) {
    let mem_cfg = runtime.memory_config();
    let target_hour = mem_cfg.librarian_hour_local.min(23);
    let at_target_hour = Local::now().hour() as u8 == target_hour;
    let wiki_sync_eligible = mem_cfg.continuity.enabled && mem_cfg.continuity.wiki_sync_enabled;
    let wiki_sync_due_daily = wiki_sync_eligible
        && at_target_hour
        && !last_continuity_wiki_sync.is_some_and(|prev| (Utc::now() - prev).num_hours() < 18);

    if !mem_cfg.auto_librarian_enabled {
        if wiki_sync_due_daily {
            info!(
                target_hour,
                "Syncing high-salience Continuity memories to Wiki (daily schedule)"
            );
            let _ = runtime.continuity.run_maintenance_tick(true).await;
            let now = Utc::now();
            *last_continuity_wiki_sync = Some(now);
            persist_timestamp(&runtime.db, LIBRARIAN_LAST_WIKI_SYNC_KEY, now);
        }
        return;
    }
    if last_run.is_some_and(|prev| (Utc::now() - prev).num_hours() < 18) {
        if wiki_sync_due_daily {
            let _ = runtime.continuity.run_maintenance_tick(true).await;
            let now = Utc::now();
            *last_continuity_wiki_sync = Some(now);
            persist_timestamp(&runtime.db, LIBRARIAN_LAST_WIKI_SYNC_KEY, now);
        }
        return;
    }
    if matches!(
        runtime.db.has_active_or_blocked_run_for_agent("jarvis"),
        Ok(Some(_))
    ) {
        return;
    }
    let uncompiled = runtime
        .kb
        .lint()
        .map(|r| r.uncompiled_raw_sources.len())
        .unwrap_or(0);
    let should_run = (uncompiled >= 1 && at_target_hour) || uncompiled >= 4;
    if !should_run {
        if wiki_sync_due_daily {
            info!(
                target_hour,
                "Syncing high-salience Continuity memories to Wiki (0 uncompiled raw sources)"
            );
            let _ = runtime.continuity.run_maintenance_tick(true).await;
            let now = Utc::now();
            *last_continuity_wiki_sync = Some(now);
            persist_timestamp(&runtime.db, LIBRARIAN_LAST_WIKI_SYNC_KEY, now);
        }
        return;
    }
    if wiki_sync_eligible {
        let _ = runtime.continuity.run_maintenance_tick(true).await;
        let now = Utc::now();
        *last_continuity_wiki_sync = Some(now);
        persist_timestamp(&runtime.db, LIBRARIAN_LAST_WIKI_SYNC_KEY, now);
    }
    info!(
        uncompiled,
        target_hour,
        "Firing Automatic Wiki Librarian sweep"
    );
    match runtime.trigger_wiki_librarian("wiki_librarian").await {
        Ok(resp) if resp.triggered => {
            let now = Utc::now();
            *last_run = Some(now);
            persist_timestamp(&runtime.db, LIBRARIAN_LAST_RUN_KEY, now);
        }
        Ok(_) => {}
        Err(err) => {
            warn!(%err, "Automatic Wiki Librarian run failed");
        }
    }
}

pub(crate) fn spawn_wiki_librarian_loop(
    runtime: Arc<AgentRuntime>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        info!(
            initial_delay_secs = LIBRARIAN_INITIAL_DELAY_SECS,
            interval_secs = LIBRARIAN_CHECK_INTERVAL_SECS,
            "Automatic Wiki Librarian background checker active"
        );
        let mut last_run = load_persisted_timestamp(&runtime.db, LIBRARIAN_LAST_RUN_KEY);
        let mut last_continuity_wiki_sync =
            load_persisted_timestamp(&runtime.db, LIBRARIAN_LAST_WIKI_SYNC_KEY);
        let mut first_tick = true;

        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            let delay_secs = if first_tick {
                first_tick = false;
                LIBRARIAN_INITIAL_DELAY_SECS
            } else {
                LIBRARIAN_CHECK_INTERVAL_SECS
            };
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(delay_secs)) => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                    run_wiki_librarian_tick(
                        &runtime,
                        &mut last_run,
                        &mut last_continuity_wiki_sync,
                    )
                    .await;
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
