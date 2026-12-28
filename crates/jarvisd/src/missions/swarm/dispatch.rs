//! Swarm coordinator reactive wakeups, worker turn dispatch, live completion
//! watcher, transient error auto-retry, queued steers, and fair concurrency queue.

use super::board::{has_queued_worker_mentions, post_board_message_internal};
use super::{swarm_correlation_context, truncate_summary};
use crate::missions::budget::{check_preflight_budget, evaluate_worker_cap};
use crate::missions::lifecycle::{emit_mission_step_updated, spawn_mission_run};
use crate::state::AgentRuntime;
use anyhow::{anyhow, Result};
use jarvis_core::{
    BusEvent, ContextRequest, ContextZone, EventKind, InjectionProfile, MemoryCategory,
    MemoryVisibility, MissionStatus, MissionStepStatus, RunStatus, SwarmRecord, SwarmWorkerRecord,
};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};

const MAX_QUEUED_CONTINUATIONS: u8 = 5;
const MAX_AUTO_RETRIES: u8 = 2;

fn auto_retry_backoff_duration(worker_id: &str, retry_attempt: u8) -> Duration {
    #[cfg(test)]
    {
        let _ = (worker_id, retry_attempt);
        Duration::from_millis(25)
    }
    #[cfg(not(test))]
    {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as u64)
            .unwrap_or(0);
        let hash = worker_id
            .bytes()
            .fold(0u64, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u64));
        let base_ms = match retry_attempt {
            1 => 2000,
            _ => 5000,
        };
        let jitter_ms = (nanos ^ hash ^ (retry_attempt as u64).wrapping_mul(997)) % 500;
        Duration::from_millis(base_ms + jitter_ms)
    }
}

/// Returns `true` when a worker run failure looks transient/recoverable
/// (e.g. rate limit, gateway 5xx, or dropped connection).
/// Approval timeouts are excluded because retrying without operator input would only re-block.
pub fn is_recoverable_worker_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    if lower.contains("approval timed out") || lower.contains("approval request timed out") {
        return false;
    }
    const PATTERNS: &[&str] = &[
        "timeout",
        "timed out",
        "rate limit",
        "429",
        "502",
        "503",
        "504",
        "connection",
        "temporarily unavailable",
        "eof",
        "reset by peer",
        "overloaded",
    ];
    PATTERNS.iter().any(|p| lower.contains(p))
}

/// Pure coalescing gate evaluated before waking the swarm coordinator.
pub fn should_wake_coordinator(
    swarm_status: &str,
    working_count: usize,
    latest_seq: i64,
    coordinator_seen_seq: i64,
    force_immediate: bool,
) -> bool {
    if swarm_status != "active" {
        return false;
    }
    if !force_immediate && working_count > 0 {
        return false;
    }
    if !force_immediate && latest_seq <= coordinator_seen_seq {
        return false;
    }
    true
}

/// Schedules a non-blocking, single-flight reactive wakeup of the swarm coordinator on its
/// linked main thread. Coalesces concurrent worker completions into one clean synthesis reply,
/// preserving any overlapping wakeup via `coordinator_wake_pending` so immediate wakeups are
/// never dropped.
pub fn schedule_coordinator_wakeup(
    rt: Arc<AgentRuntime>,
    swarm_id: String,
    force_immediate: bool,
) {
    tokio::spawn(async move {
        {
            let mut locks = rt.mission_coord.coordinator_wake_locks.lock().await;
            if !locks.insert(swarm_id.clone()) {
                let mut pending = rt.mission_coord.coordinator_wake_pending.lock().await;
                let entry = pending.entry(swarm_id).or_insert(false);
                *entry |= force_immediate;
                return;
            }
        }

        let mut next_force = force_immediate;
        loop {
            run_coordinator_wakeup(&rt, &swarm_id, next_force).await;

            let mut locks = rt.mission_coord.coordinator_wake_locks.lock().await;
            let mut pending = rt.mission_coord.coordinator_wake_pending.lock().await;
            if let Some(pending_force) = pending.remove(&swarm_id) {
                next_force = pending_force;
            } else {
                locks.remove(&swarm_id);
                break;
            }
        }
    });
}

async fn run_coordinator_wakeup(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
    force_immediate: bool,
) {
    let Some(mut swarm) = rt.db.get_swarm(swarm_id).ok().flatten() else {
        return;
    };
    if swarm.status != "active" {
        return;
    }
    if let Some(ref mid) = swarm.mission_id {
        let Some(mission) = rt.db.get_mission(mid).ok().flatten() else {
            return;
        };
        if !mission.status.is_active() {
            return;
        }
        if check_preflight_budget(rt, mid).await.is_err() {
            return;
        }
    }
    let Some(coord_tid) = swarm
        .coordinator_thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
    else {
        return;
    };

    let mut working_count = swarm
        .workers
        .iter()
        .filter(|w| w.status == "working")
        .count();
    let mut latest_seq = rt.db.get_swarm_latest_seq(swarm_id).unwrap_or(0);
    let mut coord_seen = rt.db.get_swarm_coordinator_seen_seq(swarm_id).unwrap_or(0);

    if !should_wake_coordinator(
        &swarm.status,
        working_count,
        latest_seq,
        coord_seen,
        force_immediate,
    ) {
        return;
    }

    // If the coordinator thread currently has an active run (e.g. still finishing its initial
    // planning turn while a fast worker completed), wait cleanly for it to reach a terminal
    // status before waking so no wakeup is dropped and no overlapping runs are spawned.
    let mut bus_rx = rt.bus.subscribe();
    if rt.db.has_active_run_for_thread(&coord_tid).unwrap_or(false) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        loop {
            if !rt.db.has_active_run_for_thread(&coord_tid).unwrap_or(false) {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                warn!(
                    swarm_id = %swarm_id,
                    coordinator_thread_id = %coord_tid,
                    "Timed out waiting for active coordinator run to finish before swarm wakeup"
                );
                return;
            }
            tokio::select! {
                ev = bus_rx.recv() => {
                    if let Ok(event) = ev {
                        if event.thread_id.as_deref() == Some(coord_tid.as_str())
                            && matches!(
                                event.kind,
                                EventKind::AgentRunCompleted
                                    | EventKind::AgentRunFailed
                                    | EventKind::AgentRunCanceled
                            )
                        {
                            continue;
                        }
                    }
                }
                _ = interval.tick() => {}
            }
        }

        // Re-load fresh swarm state & re-check mission/budget + coalescing conditions after waiting
        let Some(refreshed) = rt.db.get_swarm(swarm_id).ok().flatten() else {
            return;
        };
        swarm = refreshed;
        if let Some(ref mid) = swarm.mission_id {
            let Some(mission) = rt.db.get_mission(mid).ok().flatten() else {
                return;
            };
            if !mission.status.is_active() {
                return;
            }
            if check_preflight_budget(rt, mid).await.is_err() {
                return;
            }
        }
        working_count = swarm
            .workers
            .iter()
            .filter(|w| w.status == "working")
            .count();
        latest_seq = rt.db.get_swarm_latest_seq(swarm_id).unwrap_or(0);
        coord_seen = rt.db.get_swarm_coordinator_seen_seq(swarm_id).unwrap_or(0);

        if !should_wake_coordinator(
            &swarm.status,
            working_count,
            latest_seq,
            coord_seen,
            force_immediate,
        ) {
            return;
        }
    }

    let total_workers = swarm.workers.len();
    let unread = rt
        .db
        .list_swarm_messages(swarm_id, Some(coord_seen), 100)
        .unwrap_or_default();

    let new_seen = latest_seq.max(coord_seen);
    if new_seen > coord_seen {
        let _ = rt.db.set_swarm_coordinator_seen_seq(swarm_id, new_seen);
    }

    let unread_block = if unread.is_empty() {
        "(No new board messages)".to_string()
    } else {
        unread
            .iter()
            .map(|m| format!("#{} [{}] ({}): {}", m.seq, m.sender, m.kind, m.content))
            .collect::<Vec<_>>()
            .join("\n")
    };

    let roster_block = if swarm.workers.is_empty() {
        "- (No workers)".to_string()
    } else {
        swarm
            .workers
            .iter()
            .map(|w| {
                let summary = w
                    .last_summary
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("(no summary yet)");
                format!(
                    "- `@{}` | status: `{}` | role: {} | summary: {}",
                    w.roster_name, w.status, w.role, summary
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let mut worker_outputs = Vec::new();
    for w in &swarm.workers {
        if w.status == "working" {
            continue;
        }
        let latest_reply = rt
            .db
            .list_messages(&w.thread_id, 200)
            .ok()
            .and_then(|msgs| {
                msgs.into_iter()
                    .rev()
                    .find(|m| m.role == "assistant" && !m.content.trim().is_empty())
                    .map(|m| m.content)
            });
        if let Some(reply) = latest_reply {
            worker_outputs.push(format!(
                "### @{} ({}, status: {})\n{}",
                w.roster_name,
                w.role,
                w.status,
                truncate_summary(&reply, 2000)
            ));
        }
    }
    let outputs_block = if worker_outputs.is_empty() {
        "(No completed worker outputs yet)".to_string()
    } else {
        worker_outputs.join("\n\n")
    };

    let wakeup_prompt = format!(
        "[Internal Swarm Coordinator Wakeup — Swarm `{}` (id: `{}`)]\n\
         Swarm Goal: {}\n\
         Active working workers: {} / {}\n\n\
         ## Current Roster Status\n\
         {}\n\n\
         ## Unread Swarm Board Messages\n\
         {}\n\n\
         ## Worker Latest Responses\n\
         {}\n\n\
         ## Coordinator Next Steps\n\
         - Synthesize all workers' outputs clearly and report the complete answer directly to the user in this main thread.\n\
         - Call `jarvis_swarm_read_worker` first if any worker summary is truncated or needs deeper inspection.\n\
         - If all work is verified and complete, call `jarvis_swarm_update_status` with `swarm_id: \"{}\"` and `status: \"completed\"`, and post a brief `[done]` summary to the board (without `@` mentions).\n\
         - If any worker errored or needs follow-up, steer it via `jarvis_swarm_post` or explain the blocker clearly to the user.",
        swarm.title,
        swarm.id,
        swarm.goal,
        working_count,
        total_workers,
        roster_block,
        unread_block,
        outputs_block,
        swarm.id,
    );

    info!(
        swarm_id = %swarm.id,
        coordinator_thread_id = %coord_tid,
        working_count,
        total_workers,
        latest_seq,
        force_immediate,
        "Waking swarm coordinator on main thread"
    );

    let corr = swarm_correlation_context(rt, swarm.mission_id.as_deref());
    if let Err(err) = rt
        .trigger_internal_continuation("jarvis", &coord_tid, wakeup_prompt, "swarm_wakeup", corr)
        .await
    {
        warn!(
            swarm_id = %swarm.id,
            coordinator_thread_id = %coord_tid,
            %err,
            "Failed to trigger swarm coordinator wakeup"
        );
    }
}

pub(super) fn trigger_worker_turn<'a>(
    rt: &'a Arc<AgentRuntime>,
    swarm: &'a SwarmRecord,
    worker: &'a SwarmWorkerRecord,
    latest_seq: i64,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
    trigger_worker_turn_with_depth(rt, swarm, worker, latest_seq, 0)
}

fn trigger_worker_turn_with_depth<'a>(
    rt: &'a Arc<AgentRuntime>,
    swarm: &'a SwarmRecord,
    worker: &'a SwarmWorkerRecord,
    latest_seq: i64,
    queued_depth: u8,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
        let dispatch_guard = rt.acquire_swarm_dispatch_lock(&swarm.id).await;

        // Re-check fresh worker state under dispatch lock to prevent duplicate concurrent spawns.
        if let Ok(Some(fresh_worker)) = rt.db.get_swarm_worker(&worker.id) {
            if fresh_worker.status == "stopped" {
                return Ok(());
            }
            if matches!(fresh_worker.status.as_str(), "working" | "blocked") {
                if let Some(ref rid) = fresh_worker.active_run_id {
                    let is_still_live = rt
                        .active_cancels
                        .read()
                        .map(|g| g.contains_key(rid))
                        .unwrap_or(false);
                    if is_still_live {
                        return Ok(());
                    }
                }
            }
        }

        // Stage 1 Pre-Flight Budget Gate & Per-Mission Worker Concurrency Cap
        let linked_mission_step_id: Option<String> = if let Some(ref mid) = swarm.mission_id {
            check_preflight_budget(rt, mid).await?;
            if let Some(mission) = rt.db.get_mission(mid)? {
                if !mission.status.is_active() {
                    return Ok(());
                }
                let guardrails = rt.guardrails_config();
                let active_working = rt
                    .db
                    .list_swarm_workers(&swarm.id)
                    .unwrap_or_default()
                    .iter()
                    .filter(|w| w.id != worker.id && w.status == "working")
                    .count() as u32;
                let (cap, at_cap) =
                    evaluate_worker_cap(&mission.budget, &guardrails, active_working);
                if at_cap {
                    info!(
                        mission_id = %mid,
                        swarm_id = %swarm.id,
                        worker = %worker.roster_name,
                        active_working,
                        cap,
                        "Worker kept in waiting queue due to per-mission max_workers cap"
                    );
                    return Ok(());
                }
            }
            rt.db
                .list_mission_steps(mid)
                .ok()
                .and_then(|steps| {
                    steps
                        .into_iter()
                        .find(|s| s.swarm_worker_id.as_deref() == Some(worker.id.as_str()))
                        .map(|s| s.id)
                })
        } else {
            None
        };

        let unread = rt
            .db
            .list_swarm_messages(&swarm.id, Some(worker.last_seen_seq), 50)?;
        let max_seen_seq = unread
            .last()
            .map(|m| m.seq)
            .unwrap_or(latest_seq)
            .max(worker.last_seen_seq);

        let board_feed = if unread.is_empty() {
            "(No new messages)".to_string()
        } else {
            unread
                .iter()
                .map(|m| format!("#{} [{}] ({}): {}", m.seq, m.sender, m.kind, m.content))
                .collect::<Vec<_>>()
                .join("\n")
        };

        let workspace_note = match worker.worktree_path.as_deref() {
            Some(wt) => format!("Isolated git worktree: `{wt}`"),
            None => format!(
                "Shared workspace: `{}`",
                swarm.working_directory.as_deref().unwrap_or(".")
            ),
        };

        let continuity_section = {
            let continuity_cfg = rt.continuity_config();
            if worker.last_seen_seq == 0 && continuity_cfg.enabled {
                let worker_workdir = worker
                    .worktree_path
                    .clone()
                    .or_else(|| swarm.working_directory.clone());
                let scope_meta = json!({
                    "swarm_id": swarm.id,
                    "mission_id": swarm.mission_id,
                    "roster_name": worker.roster_name,
                });
                let inferred_scope = jarvis_core::infer_scope_from_context(
                    worker_workdir.as_deref(),
                    &scope_meta,
                );
                let inferred_zone = jarvis_core::infer_zone_from_context(
                    worker_workdir.as_deref(),
                    Some(&inferred_scope),
                    &continuity_cfg.default_zone,
                );
                // Swarm workers NEVER receive Personal zone memories.
                let effective_zone = match inferred_zone {
                    ContextZone::Enterprise => ContextZone::Enterprise,
                    _ => ContextZone::Global,
                };
                let mut allowed_scopes = vec!["global".to_string(), "workspace".to_string()];
                if !inferred_scope.is_empty() && !allowed_scopes.contains(&inferred_scope) {
                    allowed_scopes.push(inferred_scope);
                }
                if let Some(ref mid) = swarm.mission_id {
                    allowed_scopes.push(format!("mission:{mid}"));
                }
                let ctx_req = ContextRequest {
                    agent_id: worker.agent_id.clone(),
                    thread_id: Some(worker.thread_id.clone()),
                    run_id: None,
                    mission_id: swarm.mission_id.clone(),
                    user_prompt: format!("{}\n{}", swarm.goal, board_feed),
                    working_directory: worker_workdir,
                    zone: effective_zone,
                    allowed_zones: vec![ContextZone::Global, ContextZone::Enterprise],
                    allowed_scopes,
                    allowed_categories: vec![MemoryCategory::Semantic, MemoryCategory::Procedural],
                    allowed_visibilities: vec![MemoryVisibility::Workforce],
                    profile: InjectionProfile::SwarmWorkerMinimal,
                    budget_tokens: Some(continuity_cfg.swarm_budget_tokens),
                    since_ts: None,
                    dry_run: false,
                };
                match rt.continuity.prepare_injection(&ctx_req).await {
                    Ok(rendered) if !rendered.prompt_block.trim().is_empty() => {
                        format!("\n\n{}", rendered.prompt_block.trim())
                    }
                    Ok(_) => String::new(),
                    Err(err) => {
                        warn!(
                            swarm_id = %swarm.id,
                            worker = %worker.roster_name,
                            %err,
                            "Failed to prepare SwarmWorkerMinimal continuity context"
                        );
                        String::new()
                    }
                }
            } else {
                String::new()
            }
        };

        let turn_prompt = format!(
            "You are swarm worker `@{}` (role: {}) in Jarvis Swarm `{}` (swarm_id: `{}`).\n\
             Swarm Goal: {}\n\
             {}{}\n\n\
             ## New Swarm Board Messages\n\
             {}\n\n\
             ## Collaboration Rules\n\
             - You can read the shared board with `jarvis_swarm_read_board` and post updates with `jarvis_swarm_post` (always pass `swarm_id: \"{}\"` and `sender: \"{}\"`).\n\
             - Mention peers with `@<roster_name>` when handing off or requesting input.\n\
             - When your assigned work is complete, include `[done]` and a concise summary for `@coordinator`.",
            worker.roster_name,
            worker.role,
            swarm.title,
            swarm.id,
            swarm.goal,
            workspace_note,
            continuity_section,
            board_feed,
            swarm.id,
            worker.roster_name,
        );

        let worker_corr = swarm_correlation_context(rt, swarm.mission_id.as_deref());
        let run = if let Some(ref mid) = swarm.mission_id {
            let agent = rt
                .get_agent(&worker.agent_id)
                .or_else(|_| rt.get_agent("jarvis"))?;
            let thread = rt
                .db
                .get_thread(&worker.thread_id)?
                .ok_or_else(|| anyhow!("worker thread `{}` not found", worker.thread_id))?;
            spawn_mission_run(
                rt,
                agent,
                thread,
                mid,
                linked_mission_step_id.as_deref(),
                turn_prompt,
                false,
                format!("swarm:{}", swarm.id),
                worker_corr.clone(),
                true,
            )?
        } else {
            rt.trigger_agent(
                &worker.agent_id,
                Some(turn_prompt),
                Some(worker.thread_id.clone()),
                &format!("swarm:{}", swarm.id),
                worker_corr.clone(),
                false,
                Vec::new(),
            )
            .await?
        };

        if let (Some(ref mid), Some(ref sid_step)) = (&swarm.mission_id, &linked_mission_step_id) {
            if let Ok(Some(running_step)) = rt.db.update_mission_step(
                sid_step,
                Some(MissionStepStatus::Running),
                Some(&run.id),
                0,
                None,
                None,
            ) {
                emit_mission_step_updated(rt, mid, &running_step, &worker_corr.correlation_id);
            }
        }

        if let Ok(Some(updated)) = rt.db.update_swarm_worker_state(
            &worker.id,
            Some("working"),
            Some(Some(&run.id)),
            Some(max_seen_seq),
            None,
        ) {
            let _ = rt.bus.publish(
                BusEvent::new(
                    format!("swarm.{}.worker", swarm.id),
                    EventKind::SwarmWorkerUpdated,
                    Some(updated.agent_id.clone()),
                    Some(updated.thread_id.clone()),
                    Some(run.id.clone()),
                    worker_corr.clone(),
                    json!({ "swarm_id": swarm.id, "worker": updated }),
                )
                .with_mission_id(swarm.mission_id.clone()),
            );
        }

        drop(dispatch_guard);

        // Spawn watcher task to observe run completion, update worker status, and sync board summary
        let rt_watch = Arc::clone(rt);
        let swarm_id = swarm.id.clone();
        let mission_id_opt = swarm.mission_id.clone();
        let step_id_opt = linked_mission_step_id.clone();
        let worker_id = worker.id.clone();
        let roster_name = worker.roster_name.clone();
        let thread_id = worker.thread_id.clone();
        let run_id = run.id.clone();
        let seq_before_turn = max_seen_seq;

        tokio::spawn(async move {
            let mut bus_rx = rt_watch.bus.subscribe();
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            let mut is_blocked = false;

            let final_run = loop {
                if let Ok(Some(r)) = rt_watch.db.get_run(&run_id) {
                    if matches!(
                        r.status,
                        RunStatus::Completed
                            | RunStatus::Failed
                            | RunStatus::Canceled
                            | RunStatus::Interrupted
                    ) {
                        break r;
                    }
                    if matches!(r.status, RunStatus::WaitingApproval | RunStatus::WaitingInput) {
                        if !is_blocked {
                            let is_active_for_run = rt_watch
                                .db
                                .get_swarm_worker(&worker_id)
                                .ok()
                                .flatten()
                                .is_some_and(|w| {
                                    w.status != "stopped"
                                        && w.active_run_id.as_deref() == Some(run_id.as_str())
                                });
                            if is_active_for_run {
                                is_blocked = true;
                                let is_approval = matches!(r.status, RunStatus::WaitingApproval);
                                let blocked_summary = if is_approval {
                                    "Waiting for approval — approve in Swarm Board or Approvals"
                                } else {
                                    "Waiting for user input"
                                };
                                if let Ok(Some(updated)) = rt_watch.db.update_swarm_worker_state(
                                    &worker_id,
                                    Some("blocked"),
                                    None,
                                    None,
                                    Some(Some(blocked_summary)),
                                ) {
                                    let _ = rt_watch.bus.publish(
                                        BusEvent::new(
                                            format!("swarm.{swarm_id}.worker"),
                                            EventKind::SwarmWorkerUpdated,
                                            Some(updated.agent_id.clone()),
                                            Some(updated.thread_id.clone()),
                                            Some(run_id.clone()),
                                            worker_corr.clone(),
                                            json!({ "swarm_id": swarm_id, "worker": updated }),
                                        )
                                        .with_mission_id(mission_id_opt.clone()),
                                    );
                                }
                                let notice = if is_approval {
                                    format!("[approval] @{roster_name} is paused waiting for approval")
                                } else {
                                    format!("[input] @{roster_name} is paused waiting for user input")
                                };
                                let _ = post_board_message_internal(
                                    &rt_watch,
                                    &swarm_id,
                                    &roster_name,
                                    &notice,
                                    "update",
                                    false,
                                    false,
                                )
                                .await;
                            }
                        }
                    } else if matches!(r.status, RunStatus::Running) && is_blocked {
                        is_blocked = false;
                        let is_active_for_run = rt_watch
                            .db
                            .get_swarm_worker(&worker_id)
                            .ok()
                            .flatten()
                            .is_some_and(|w| {
                                w.status != "stopped"
                                    && w.active_run_id.as_deref() == Some(run_id.as_str())
                            });
                        if is_active_for_run {
                            if let Ok(Some(updated)) = rt_watch.db.update_swarm_worker_state(
                                &worker_id,
                                Some("working"),
                                None,
                                None,
                                None,
                            ) {
                                let _ = rt_watch.bus.publish(
                                    BusEvent::new(
                                        format!("swarm.{swarm_id}.worker"),
                                        EventKind::SwarmWorkerUpdated,
                                        Some(updated.agent_id.clone()),
                                        Some(updated.thread_id.clone()),
                                        Some(run_id.clone()),
                                        worker_corr.clone(),
                                        json!({ "swarm_id": swarm_id, "worker": updated }),
                                    )
                                    .with_mission_id(mission_id_opt.clone()),
                                );
                            }
                        }
                    }
                } else {
                    return;
                }

                tokio::select! {
                    ev = bus_rx.recv() => {
                        if let Ok(event) = ev {
                            if event.run_id.as_deref() == Some(run_id.as_str()) {
                                match event.kind {
                                    EventKind::AgentRunCompleted
                                    | EventKind::AgentRunFailed
                                    | EventKind::AgentRunCanceled => {
                                        if let Ok(Some(r)) = rt_watch.db.get_run(&run_id) {
                                            break r;
                                        }
                                    }
                                    EventKind::ApprovalRequested
                                    | EventKind::ApprovalDecided
                                    | EventKind::ClarificationRequested
                                    | EventKind::ClarificationAnswered => {
                                        // Re-check run status immediately on the next loop iteration
                                        continue;
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    _ = interval.tick() => {}
                }
            };

            let Some(current_worker) = rt_watch.db.get_swarm_worker(&worker_id).ok().flatten()
            else {
                return;
            };

            // Guard against stale watchers: if a newer turn (`retry_worker`) or explicit stop
            // already replaced/cleared `active_run_id`, never clobber the worker's current state.
            if current_worker.active_run_id.as_deref() != Some(run_id.as_str()) {
                if current_worker.status == "stopped" {
                    dispatch_next_waiting_worker(&rt_watch, &swarm_id).await;
                }
                return;
            }

            // Respect explicit stop_worker / stop_swarm calls while the turn was running
            if current_worker.status == "stopped" {
                let _ = rt_watch.db.update_swarm_worker_state(
                    &worker_id,
                    Some("stopped"),
                    Some(None),
                    None,
                    None,
                );
                dispatch_next_waiting_worker(&rt_watch, &swarm_id).await;
                return;
            }

            // Auto-recovery for transient failures (up to MAX_AUTO_RETRIES automatic retries per brief).
            // NEVER auto-retry when the parent mission was paused for budget or is no longer active.
            let mission_paused_or_inactive = mission_id_opt
                .as_deref()
                .and_then(|mid| rt_watch.db.get_mission(mid).ok().flatten())
                .is_some_and(|m| !m.status.is_active());
            if final_run.status == RunStatus::Failed && !mission_paused_or_inactive {
                let err_msg = final_run
                    .error
                    .clone()
                    .unwrap_or_else(|| "Worker turn failed.".to_string());
                if !err_msg.to_ascii_lowercase().contains("budget exceeded")
                    && is_recoverable_worker_error(&err_msg)
                {
                    if let Some(latest_swarm) = rt_watch.db.get_swarm(&swarm_id).ok().flatten() {
                        if latest_swarm.status == "active" {
                            let retry_key = format!("{worker_id}:{seq_before_turn}");
                            let next_retry_attempt: Option<u8> = {
                                let mut guard = rt_watch
                                    .mission_coord
                                    .worker_auto_retries
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner());
                                let count = guard.entry(retry_key).or_insert(0);
                                if *count < MAX_AUTO_RETRIES {
                                    *count += 1;
                                    Some(*count)
                                } else {
                                    None
                                }
                            };
                            if let Some(retry_attempt) = next_retry_attempt {
                                // Reset worker to `"waiting"` with no active run before backoff sleep.
                                if let Ok(Some(reset_worker)) = rt_watch.db.update_swarm_worker_state(
                                    &worker_id,
                                    Some("waiting"),
                                    Some(None),
                                    None,
                                    None,
                                ) {
                                    let _ = rt_watch.bus.publish(
                                        BusEvent::new(
                                            format!("swarm.{swarm_id}.worker"),
                                            EventKind::SwarmWorkerUpdated,
                                            Some(reset_worker.agent_id.clone()),
                                            Some(reset_worker.thread_id.clone()),
                                            None,
                                            worker_corr.clone(),
                                            json!({ "swarm_id": swarm_id, "worker": reset_worker }),
                                        )
                                        .with_mission_id(mission_id_opt.clone()),
                                    );
                                }
                                let short_err = truncate_summary(&err_msg, 160);
                                let recovery_note = format!(
                                    "[recovery] @{roster_name} failed ({short_err}) — automatically restarting worker (attempt {}/{})...",
                                    retry_attempt + 1,
                                    MAX_AUTO_RETRIES + 1
                                );
                                let _ = post_board_message_internal(
                                    &rt_watch,
                                    &swarm_id,
                                    "coordinator",
                                    &recovery_note,
                                    "update",
                                    false,
                                    false,
                                )
                                .await;
                                tokio::time::sleep(auto_retry_backoff_duration(
                                    &worker_id,
                                    retry_attempt,
                                ))
                                .await;

                                let still_active_mission = mission_id_opt
                                    .as_deref()
                                    .and_then(|mid| rt_watch.db.get_mission(mid).ok().flatten())
                                    .map(|m| m.status.is_active())
                                    .unwrap_or(true);
                                let latest_swarm_after_backoff =
                                    rt_watch.db.get_swarm(&swarm_id).ok().flatten();
                                let refreshed_worker =
                                    rt_watch.db.get_swarm_worker(&worker_id).ok().flatten();
                                if let (Some(sw), Some(rw)) =
                                    (latest_swarm_after_backoff, refreshed_worker)
                                {
                                    if rw.status != "waiting" {
                                        // Worker was stopped or manually retried during backoff.
                                        return;
                                    }
                                    if sw.status == "active" && still_active_mission {
                                        let latest_seq = rt_watch
                                            .db
                                            .get_swarm_latest_seq(&swarm_id)
                                            .unwrap_or(seq_before_turn);
                                        match trigger_worker_turn(
                                            &rt_watch,
                                            &sw,
                                            &rw,
                                            latest_seq,
                                        )
                                        .await
                                        {
                                            Ok(()) => return,
                                            Err(err) => {
                                                warn!(
                                                    swarm_id = %swarm_id,
                                                    worker = %roster_name,
                                                    %err,
                                                    "Auto-recovery restart failed for swarm worker"
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Only inspect assistant replies written during THIS run so an empty Turn 2 never
            // inherits a stale `"[done]"` from Turn 1.
            let latest_assistant_reply = rt_watch
                .latest_assistant_message_since(&thread_id, Some(final_run.started_at))
                .map(|m| m.content)
                .unwrap_or_default();

            let worker_posts = rt_watch
                .db
                .list_swarm_messages_by_sender_since(&swarm_id, &roster_name, seq_before_turn)
                .unwrap_or_default();
            let already_posted = !worker_posts.is_empty();
            let posted_done = worker_posts
                .iter()
                .any(|m| m.kind == "done" || m.content.to_ascii_lowercase().contains("[done]"));

            let reply_has_done = latest_assistant_reply
                .to_ascii_lowercase()
                .contains("[done]");

            let (next_status, summary_text, auto_kind) = match final_run.status {
                RunStatus::Completed => {
                    let is_done = reply_has_done || posted_done;
                    let summary = if let Some(last_post) = worker_posts.last() {
                        truncate_summary(&last_post.content, 360)
                    } else if !latest_assistant_reply.trim().is_empty() {
                        truncate_summary(&latest_assistant_reply, 360)
                    } else {
                        "Completed turn.".to_string()
                    };
                    (
                        if is_done { "done" } else { "waiting" },
                        summary,
                        if is_done { "done" } else { "update" },
                    )
                }
                RunStatus::Failed => {
                    let err_msg = final_run
                        .error
                        .clone()
                        .unwrap_or_else(|| "Worker turn failed.".to_string());
                    ("error", truncate_summary(&err_msg, 360), "update")
                }
                RunStatus::Canceled => ("stopped", "Stopped by user.".to_string(), "update"),
                RunStatus::Interrupted => (
                    "error",
                    final_run
                        .error
                        .clone()
                        .unwrap_or_else(|| "Worker turn interrupted.".to_string()),
                    "update",
                ),
                _ => ("waiting", "Completed turn.".to_string(), "update"),
            };

            if let Ok(Some(updated)) = rt_watch.db.update_swarm_worker_state(
                &worker_id,
                Some(next_status),
                Some(None),
                None,
                Some(Some(&summary_text)),
            ) {
                let _ = rt_watch.bus.publish(
                    BusEvent::new(
                        format!("swarm.{swarm_id}.worker"),
                        EventKind::SwarmWorkerUpdated,
                        Some(updated.agent_id.clone()),
                        Some(updated.thread_id.clone()),
                        Some(run_id.clone()),
                        worker_corr.clone(),
                        json!({ "swarm_id": swarm_id, "worker": updated }),
                    )
                    .with_mission_id(mission_id_opt.clone()),
                );
            }

            // Sync linked MissionStep status & drain any queued worker waiting on per-mission max_workers cap
            if let Some(ref mid) = mission_id_opt {
                if let Some(ref sid_step) = step_id_opt {
                    let mission_opt = rt_watch.db.get_mission(mid).ok().flatten();
                    let mission_is_budget_paused = mission_opt
                        .as_ref()
                        .is_some_and(|m| m.status == MissionStatus::PausedBudget);
                    let mission_is_terminal = mission_opt
                        .as_ref()
                        .is_some_and(|m| m.status.is_terminal());
                    let step_already_terminal = rt_watch
                        .db
                        .get_mission_step(sid_step)
                        .ok()
                        .flatten()
                        .is_some_and(|s| {
                            matches!(
                                s.status,
                                MissionStepStatus::Completed
                                    | MissionStepStatus::Failed
                                    | MissionStepStatus::Canceled
                            )
                        });
                    if !(mission_is_terminal && step_already_terminal) {
                        let next_step_status = if mission_is_budget_paused {
                            MissionStepStatus::PausedBudget
                        } else if final_run.status == RunStatus::Interrupted {
                            MissionStepStatus::Interrupted
                        } else {
                            match next_status {
                                "done" => MissionStepStatus::Completed,
                                "error" => MissionStepStatus::Failed,
                                "stopped" => MissionStepStatus::Canceled,
                                _ => MissionStepStatus::Pending,
                            }
                        };
                        let tool_calls_delta =
                            u32::try_from(final_run.steps_taken).unwrap_or(u32::MAX);
                        if let Ok(Some(updated_step)) = rt_watch.db.update_mission_step(
                            sid_step,
                            Some(next_step_status),
                            None,
                            tool_calls_delta,
                            Some(&summary_text),
                            if next_status == "error" {
                                Some(&summary_text)
                            } else {
                                None
                            },
                        ) {
                            emit_mission_step_updated(
                                &rt_watch,
                                mid,
                                &updated_step,
                                &worker_corr.correlation_id,
                            );
                        }
                    }
                }
                let _ = rt_watch.db.recompute_mission_usage(mid);
                dispatch_next_waiting_worker(&rt_watch, &swarm_id).await;
            }

            // If the worker did not explicitly post via `jarvis_swarm_post` (or hit an error),
            // post a concise update mentioning `@coordinator` so the shared board stays alive
            // and readable, then schedule reactive coordinator wakeup.
            if (!already_posted || next_status == "error") && next_status != "stopped" {
                let board_text = if next_status == "error" {
                    format!("@coordinator [error] {summary_text}")
                } else if summary_text.to_ascii_lowercase().contains("@coordinator") {
                    summary_text
                } else if next_status == "done"
                    && !summary_text.to_ascii_lowercase().contains("[done]")
                {
                    format!("@coordinator [done] {summary_text}")
                } else {
                    format!("@coordinator {summary_text}")
                };
                let _ = post_board_message_internal(
                    &rt_watch,
                    &swarm_id,
                    &roster_name,
                    &board_text,
                    auto_kind,
                    true,
                    false,
                )
                .await;
            }

            // Gap 1: Queued mid-flight steer — if another agent/coordinator/user mentioned this
            // worker (or @all) while its turn was executing, immediately launch a follow-up turn
            // and defer coordinator wakeup until the queued steer also finishes.
            if next_status != "stopped"
                && next_status != "error"
                && queued_depth < MAX_QUEUED_CONTINUATIONS
            {
                if let Some(latest_swarm) = rt_watch.db.get_swarm(&swarm_id).ok().flatten() {
                    if latest_swarm.status == "active" {
                        let queued_msgs = rt_watch
                            .db
                            .list_swarm_messages(&swarm_id, Some(seq_before_turn), 50)
                            .unwrap_or_default();
                        let latest_queued_seq = queued_msgs
                            .last()
                            .map(|m| m.seq)
                            .unwrap_or(seq_before_turn);
                        if latest_queued_seq > seq_before_turn
                            && has_queued_worker_mentions(&queued_msgs, &roster_name)
                        {
                            if let Some(refreshed_worker) =
                                rt_watch.db.get_swarm_worker(&worker_id).ok().flatten()
                            {
                                if refreshed_worker.status != "stopped" {
                                    info!(
                                        swarm_id = %swarm_id,
                                        worker = %roster_name,
                                        seq_before_turn,
                                        latest_queued_seq,
                                        queued_depth = queued_depth + 1,
                                        "Launching queued mid-flight steer turn for swarm worker"
                                    );
                                    match trigger_worker_turn_with_depth(
                                        &rt_watch,
                                        &latest_swarm,
                                        &refreshed_worker,
                                        latest_queued_seq,
                                        queued_depth + 1,
                                    )
                                    .await
                                    {
                                        Ok(()) => return,
                                        Err(err) => {
                                            warn!(
                                                swarm_id = %swarm_id,
                                                worker = %roster_name,
                                                %err,
                                                "Failed to trigger queued steer turn for swarm worker"
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if next_status != "stopped" {
                schedule_coordinator_wakeup(
                    Arc::clone(&rt_watch),
                    swarm_id.clone(),
                    next_status == "error",
                );
            }
        });

        Ok(())
    })
}

/// Fairly dispatches queued `waiting` swarm workers with unread mentions in FIFO order
/// (by earliest unread mention `seq`) whenever a peer finishes/stops/recovers or `max_workers`
/// is raised (`01-mission-schema.md` §4.2).
pub(crate) async fn dispatch_next_waiting_worker(rt: &Arc<AgentRuntime>, swarm_id: &str) {
    let Some(swarm) = rt.db.get_swarm(swarm_id).ok().flatten() else {
        return;
    };
    if swarm.status != "active" {
        return;
    }
    let Some(ref mid) = swarm.mission_id else {
        return;
    };
    let Some(mission) = rt.db.get_mission(mid).ok().flatten() else {
        return;
    };
    if !mission.status.is_active() {
        return;
    }

    let guardrails = rt.guardrails_config();
    let workers = rt.db.list_swarm_workers(swarm_id).unwrap_or_default();
    let mut active_working = workers.iter().filter(|w| w.status == "working").count() as u32;
    let (_cap, at_cap) = evaluate_worker_cap(&mission.budget, &guardrails, active_working);
    if at_cap {
        return;
    }

    let latest_seq = rt.db.get_swarm_latest_seq(swarm_id).unwrap_or(0);
    let mut candidates: Vec<(i64, chrono::DateTime<chrono::Utc>, SwarmWorkerRecord)> = Vec::new();
    for worker in workers {
        if worker.status != "waiting" || worker.last_seen_seq >= latest_seq {
            continue;
        }
        let unread = rt
            .db
            .list_swarm_messages(swarm_id, Some(worker.last_seen_seq), 50)
            .unwrap_or_default();
        let earliest_mention_seq = unread
            .iter()
            .filter(|m| {
                !m.sender.eq_ignore_ascii_case(&worker.roster_name)
                    && m.mentions
                        .iter()
                        .any(|x| x == "all" || x.eq_ignore_ascii_case(&worker.roster_name))
            })
            .map(|m| m.seq)
            .min();
        if let Some(first_seq) = earliest_mention_seq {
            candidates.push((first_seq, worker.created_at, worker));
        }
    }

    candidates.sort_by_key(|(first_seq, created_at, _)| (*first_seq, *created_at));

    for (_first_seq, _created_at, worker) in candidates {
        let (_, now_at_cap) = evaluate_worker_cap(&mission.budget, &guardrails, active_working);
        if now_at_cap {
            break;
        }
        if trigger_worker_turn(rt, &swarm, &worker, latest_seq)
            .await
            .is_ok()
        {
            active_working += 1;
        }
    }
}
