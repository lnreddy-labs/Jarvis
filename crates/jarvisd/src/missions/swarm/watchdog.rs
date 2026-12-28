//! Startup orphan recovery and periodic background Swarm stall/orphan watchdog.

use super::board::post_board_message_internal;
use super::dispatch::{dispatch_next_waiting_worker, schedule_coordinator_wakeup};
use super::swarm_correlation_context;
use crate::missions::idempotency::prune_expired_idempotency;
use crate::state::AgentRuntime;
use chrono::Utc;
use jarvis_core::{BusEvent, EventKind, RunStatus};
use serde_json::json;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tracing::{info, warn};

const WORKER_STALL_THRESHOLD_SECS: i64 = 300;
const MISSED_COORDINATOR_WAKE_THRESHOLD_SECS: i64 = 45;
const EVENT_RETENTION_DAYS: u64 = 30;
const EVENT_RETENTION_MAX_ROWS: usize = 50_000;

/// Recovers any swarm workers left in `"working"` or `"blocked"` across a daemon restart
/// so they are never stuck indefinitely with dead run IDs.
pub fn recover_orphaned_swarms_on_startup(rt: &AgentRuntime) {
    match rt.db.recover_all_orphaned_swarm_workers() {
        Ok(recovered) if recovered > 0 => {
            info!(
                recovered,
                "Recovered orphaned swarm workers from previous daemon session"
            );
        }
        Ok(_) => {}
        Err(err) => {
            warn!(%err, "Failed to recover orphaned swarm workers during startup");
        }
    }
}

/// Spawns the background Swarm stall & orphan-recovery watchdog (ticks every 30s).
/// Performs zero work when no swarms are `"active"`.
pub fn spawn_swarm_watchdog(rt: Arc<AgentRuntime>, mut shutdown_rx: watch::Receiver<bool>) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut alerted: HashSet<String> = HashSet::new();

        loop {
            if *shutdown_rx.borrow() {
                info!("Swarm watchdog shutting down");
                break;
            }
            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        info!("Swarm watchdog shutting down");
                        break;
                    }
                }
                _ = interval.tick() => {
                    run_swarm_watchdog_tick(&rt, &mut alerted).await;
                }
            }
        }
    });
}

pub(crate) async fn run_swarm_watchdog_tick(
    rt: &Arc<AgentRuntime>,
    alerted: &mut HashSet<String>,
) {
    // Periodic expired idempotency & event retention cleanup (rate-limited to once every 10 minutes)
    let should_prune = {
        let mut guard = rt
            .mission_coord
            .last_idempotency_prune
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match *guard {
            Some(last) if last.elapsed() < Duration::from_secs(600) => false,
            _ => {
                *guard = Some(Instant::now());
                true
            }
        }
    };
    if should_prune {
        let _ = prune_expired_idempotency(&rt.db);
        let _ = rt
            .db
            .prune_old_events(EVENT_RETENTION_DAYS, EVENT_RETENTION_MAX_ROWS);
    }

    let active_swarms = match rt.db.list_active_swarms() {
        Ok(list) => list,
        Err(err) => {
            warn!(%err, "Swarm watchdog failed to list active swarms");
            return;
        }
    };

    let active_ids: HashSet<&str> = active_swarms.iter().map(|s| s.id.as_str()).collect();
    let stale_swarm_ids: HashSet<String> = alerted
        .iter()
        .filter_map(|key| key.split(':').nth(1))
        .filter(|sid| !active_ids.contains(sid))
        .map(str::to_string)
        .collect();
    for stale_sid in &stale_swarm_ids {
        let worker_ids: Vec<String> = rt
            .db
            .list_swarm_workers(stale_sid)
            .unwrap_or_default()
            .into_iter()
            .map(|w| w.id)
            .collect();
        rt.mission_coord.prune_swarm(stale_sid, &worker_ids);
        if let Ok(Some(sw)) = rt.db.get_swarm(stale_sid) {
            if let Some(ref mid) = sw.mission_id {
                if rt
                    .db
                    .get_mission(mid)
                    .ok()
                    .flatten()
                    .is_some_and(|m| m.status.is_terminal())
                {
                    rt.mission_coord.prune_mission(mid);
                }
            }
        }
    }

    if active_swarms.is_empty() {
        alerted.clear();
        return;
    }

    alerted.retain(|key| {
        key.split(':')
            .nth(1)
            .map(|sid| active_ids.contains(sid))
            .unwrap_or(false)
    });

    let now = Utc::now();

    for swarm in active_swarms {
        let mut live_working_count = 0usize;
        let corr = swarm_correlation_context(rt, swarm.mission_id.as_deref());

        // 1. Orphaned / Stalled Worker check
        for worker in &swarm.workers {
            if !matches!(worker.status.as_str(), "working" | "blocked") {
                continue;
            }

            let is_live = match worker.active_run_id.as_deref() {
                Some(rid) => {
                    let in_cancels = rt
                        .active_cancels
                        .read()
                        .map(|g| g.contains_key(rid))
                        .unwrap_or(false);
                    if in_cancels {
                        true
                    } else {
                        matches!(
                            rt.db.get_run(rid).ok().flatten().map(|r| r.status),
                            Some(
                                RunStatus::Running
                                    | RunStatus::WaitingApproval
                                    | RunStatus::WaitingInput
                                    | RunStatus::WaitingAuth
                            )
                        )
                    }
                }
                None => false,
            };

            if !is_live {
                warn!(
                    swarm_id = %swarm.id,
                    worker = %worker.roster_name,
                    active_run_id = ?worker.active_run_id,
                    "Watchdog recovering orphaned swarm worker run"
                );
                if let Ok(Some(updated)) = rt.db.update_swarm_worker_state(
                    &worker.id,
                    Some("error"),
                    Some(None),
                    None,
                    Some(Some(
                        "Worker run ended unexpectedly (recovered by watchdog).",
                    )),
                ) {
                    let _ = rt.bus.publish(
                        BusEvent::new(
                            format!("swarm.{}.worker", swarm.id),
                            EventKind::SwarmWorkerUpdated,
                            Some(updated.agent_id.clone()),
                            Some(updated.thread_id.clone()),
                            None,
                            corr.clone(),
                            json!({ "swarm_id": swarm.id, "worker": updated }),
                        )
                        .with_mission_id(swarm.mission_id.clone()),
                    );
                }
                let msg = format!(
                    "[watchdog] @coordinator Worker @{} run ended unexpectedly.",
                    worker.roster_name
                );
                let _ = post_board_message_internal(
                    rt, &swarm.id, "watchdog", &msg, "update", false, false,
                )
                .await;
                dispatch_next_waiting_worker(rt, &swarm.id).await;
                schedule_coordinator_wakeup(Arc::clone(rt), swarm.id.clone(), true);
                continue;
            }

            live_working_count += 1;

            if worker.status == "working" {
                let last_activity = rt
                    .db
                    .latest_thread_activity_at(&worker.thread_id)
                    .ok()
                    .flatten()
                    .map(|ts| ts.max(worker.updated_at))
                    .unwrap_or(worker.updated_at);
                if (now - last_activity).num_seconds() >= WORKER_STALL_THRESHOLD_SECS {
                    let run_key = worker.active_run_id.as_deref().unwrap_or("none");
                    let alert_key = format!("stall:{}:{}:{}", swarm.id, worker.id, run_key);
                    if alerted.insert(alert_key) {
                        warn!(
                            swarm_id = %swarm.id,
                            worker = %worker.roster_name,
                            run_id = %run_key,
                            "Watchdog detected stalled swarm worker (>5m without thread activity)"
                        );
                        let msg = format!(
                            "[watchdog] @coordinator Worker @{} has been running for over 5 minutes without activity — check its thread via jarvis_swarm_read_worker or stop/redirect it.",
                            worker.roster_name
                        );
                        let _ = post_board_message_internal(
                            rt, &swarm.id, "watchdog", &msg, "update", false, false,
                        )
                        .await;
                        schedule_coordinator_wakeup(Arc::clone(rt), swarm.id.clone(), true);
                    }
                }
            }
        }

        // 2. Missed Coordinator Wakeup safety net
        if live_working_count == 0 && !swarm.workers.is_empty() {
            if let Some(coord_tid) = swarm
                .coordinator_thread_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let latest_seq = rt.db.get_swarm_latest_seq(&swarm.id).unwrap_or(0);
                let coord_seen = rt.db.get_swarm_coordinator_seen_seq(&swarm.id).unwrap_or(0);
                if latest_seq > coord_seen
                    && !rt.db.has_active_run_for_thread(coord_tid).unwrap_or(false)
                {
                    let unread = rt
                        .db
                        .list_swarm_messages(&swarm.id, Some(coord_seen), 200)
                        .unwrap_or_default();
                    if let Some(latest_msg) = unread.last() {
                        if (now - latest_msg.created_at).num_seconds()
                            >= MISSED_COORDINATOR_WAKE_THRESHOLD_SECS
                        {
                            let alert_key = format!("missed_coord:{}:{}", swarm.id, latest_seq);
                            if alerted.insert(alert_key) {
                                info!(
                                    swarm_id = %swarm.id,
                                    latest_seq,
                                    coord_seen,
                                    "Watchdog firing missed coordinator wakeup safety net"
                                );
                                schedule_coordinator_wakeup(
                                    Arc::clone(rt),
                                    swarm.id.clone(),
                                    false,
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}
