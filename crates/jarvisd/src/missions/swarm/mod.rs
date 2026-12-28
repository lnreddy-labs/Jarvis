//! Layer 4B — Agent Swarm orchestration, lifecycle, and submodule exports.
//!
//! Decomposed into cohesive submodules:
//! - [`board`] — Swarm message board persistence, `@mention` parsing, and wake routing.
//! - [`workers`] — Worker roster management, capability narrowing, stop/retry, and model switching.
//! - [`dispatch`] — Worker turn execution, auto-retry, queued steers, fair concurrency, and coordinator wakeups.
//! - [`worktrees`] — Isolated git worktree creation, cleanup, diff inspection, and cherry-pick merge.
//! - [`watchdog`] — Startup orphan recovery and background stall/orphan-recovery watchdog.

mod board;
mod dispatch;
mod watchdog;
mod workers;
mod worktrees;

#[cfg(test)]
mod tests;

#[cfg(test)]
pub use board::{
    board_post_coordinator_wake_mode, has_queued_worker_mentions, parse_swarm_mentions,
};
pub use board::post_board_message;
pub(crate) use dispatch::dispatch_next_waiting_worker;
#[cfg(test)]
pub use dispatch::{
    is_recoverable_worker_error, schedule_coordinator_wakeup, should_wake_coordinator,
};
#[cfg(test)]
pub(crate) use watchdog::run_swarm_watchdog_tick;
pub use watchdog::{recover_orphaned_swarms_on_startup, spawn_swarm_watchdog};
pub use workers::{
    add_worker, remove_worker, resolve_worker_capability_spec, retry_worker, sanitize_roster_name,
    set_worker_model, stop_worker,
};
pub use worktrees::{get_worker_worktree_diff, merge_worker_worktree};

use crate::db::derive_thread_title_from_prompt;
use crate::state::AgentRuntime;
use anyhow::{anyhow, Result};
use jarvis_core::{
    BusEvent, CancelMissionRequest, CompleteMissionRequest, CorrelationContext,
    CreateMissionRequest, CreateSwarmRequest, EventKind, FailMissionRequest, MissionMode,
    MissionSource, MissionStatus, SwarmDetailResponse, SwarmMessageRecord, SwarmRecord,
};
use serde_json::json;
use std::sync::Arc;
use tracing::warn;

/// Resolves the `CorrelationContext` for a swarm by inheriting its linked parent Mission's
/// `correlation_id` when present, falling back to `CorrelationContext::root()` only when absent.
pub(crate) fn swarm_correlation_context(
    rt: &AgentRuntime,
    mission_id: Option<&str>,
) -> CorrelationContext {
    if let Some(mid) = mission_id {
        if let Ok(Some(mission)) = rt.db.get_mission(mid) {
            let trimmed = mission.correlation_id.trim();
            if !trimmed.is_empty() {
                return CorrelationContext {
                    correlation_id: trimmed.to_string(),
                    hop_count: 0,
                    causation_event_id: None,
                };
            }
        }
    }
    CorrelationContext::root()
}

pub fn normalize_swarm_status(raw: &str) -> Result<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "active" => Ok("active"),
        "paused" => Ok("paused"),
        "completed" | "done" => Ok("completed"),
        "failed" | "error" => Ok("failed"),
        other => Err(anyhow!(
            "invalid swarm status `{other}`; expected active, paused, completed, or failed"
        )),
    }
}

pub fn build_coordinator_prompt(rt: &AgentRuntime, swarm: &SwarmRecord) -> String {
    let specialists: Vec<String> = rt
        .list_agent_summaries()
        .into_iter()
        .filter(|a| a.id != "jarvis" && a.enabled)
        .map(|a| format!("- `{}` ({}): {}", a.id, a.name, a.description))
        .collect();

    let specialist_block = if specialists.is_empty() {
        "- (No custom specialist agents enabled; you can spawn `jarvis` workers with distinct roles.)"
            .to_string()
    } else {
        specialists.join("\n")
    };

    let workdir = swarm
        .working_directory
        .as_deref()
        .unwrap_or("(default workspace)");

    format!(
        "You are the coordinator for Jarvis Swarm `{}` (id: `{}`).\n\
         Working directory: `{}`\n\n\
         ## Swarm Goal\n\
         {}\n\n\
         ## Available Specialist Agents\n\
         {}\n\n\
         ## Orchestration Instructions\n\
         1. **Stay out of direct code edits**: Your job is planning, delegation, review coordination, and final synthesis — delegate implementation work to workers rather than editing source files yourself.\n\
         2. **Split by disjoint file ownership**: Decompose the goal into clear, non-overlapping slices and state explicitly in each worker's `brief` which files/modules it owns and must not touch. Spawn workers with `jarvis_swarm_add_worker` (passing `swarm_id: \"{}\"`), descriptive `roster_name`s (e.g. `backend`, `frontend`, `verifier`), matching `agent_id` (or `jarvis`), and `workspace_mode`: use `\"worktree\"` for parallel editors and `\"inherit\"` for read-only reviewers/verifiers.\n\
         3. **Spawn a dedicated read-only `@verifier`**: For code or multi-worker tasks, spawn 1 dedicated read-only `@verifier` per 2–4 editing workers (`workspace_mode: \"inherit\"`, optionally on a different model for independent review). Instruct `@verifier` to review diffs, run build/test checks without editing files, and bounce concrete file/line fixes directly back to `@<worker>` by name.\n\
         4. **Treat `@mentions` as wakeup doorbells**: Every `@mention` wakes that agent and consumes a turn. Mention only the peer(s) who need to act next (e.g. `@backend`, `@verifier`) and avoid unnecessary `@all` broadcasts.\n\
         5. **End your turn after spawning**: After launching workers via `jarvis_swarm_add_worker`, briefly tell the user what workers were launched and end your turn — Jarvis will automatically wake you in this main thread once workers finish or need your input (do NOT poll or sleep in a loop!).\n\
         6. **Monitor & steer**: Use `jarvis_swarm_read_board`, `jarvis_swarm_read_worker` (to inspect any worker's full transcript, reasoning, and tool calls), and `jarvis_swarm_post` (with `sender: \"coordinator\"` and targeted `@<roster_name>` mentions) to steer workers, review outputs, and coordinate handoffs.\n\
         7. **Finish cleanly**: Once `@verifier` confirms all checks are green and work is complete, call `jarvis_swarm_update_status` (with `status: \"completed\"`) and deliver a clear synthesized answer directly to the user.",
        swarm.title,
        swarm.id,
        workdir,
        swarm.goal,
        specialist_block,
        swarm.id,
    )
}

pub fn get_swarm_detail(rt: &AgentRuntime, swarm_id: &str) -> Result<Option<SwarmDetailResponse>> {
    get_swarm_detail_paginated(rt, swarm_id, None, 200)
}

pub fn get_swarm_detail_paginated(
    rt: &AgentRuntime,
    swarm_id: &str,
    before_seq: Option<i64>,
    limit: usize,
) -> Result<Option<SwarmDetailResponse>> {
    let Some(swarm) = rt.db.get_swarm(swarm_id)? else {
        return Ok(None);
    };
    let effective_limit = limit.clamp(1, 500);
    let messages = rt
        .db
        .list_latest_swarm_messages(swarm_id, before_seq, effective_limit)?;
    Ok(Some(SwarmDetailResponse { swarm, messages }))
}

#[cfg(test)]
pub async fn create_swarm(
    rt: &Arc<AgentRuntime>,
    req: CreateSwarmRequest,
) -> Result<SwarmDetailResponse> {
    create_swarm_with_source(rt, req, MissionSource::Manual).await
}

pub async fn create_swarm_with_source(
    rt: &Arc<AgentRuntime>,
    req: CreateSwarmRequest,
    source: MissionSource,
) -> Result<SwarmDetailResponse> {
    let goal = req.goal.trim();
    if goal.is_empty() {
        return Err(anyhow!("swarm `goal` must not be empty"));
    }

    let title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            let derived = derive_thread_title_from_prompt(goal);
            if derived == "New thread" {
                "Agent Swarm".to_string()
            } else {
                derived
            }
        });

    let coordinator_thread_id = req
        .coordinator_thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());

    let working_directory = req
        .working_directory
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| {
            coordinator_thread_id
                .as_deref()
                .and_then(|tid| rt.db.get_thread(tid).ok().flatten())
                .and_then(|t| t.working_directory)
        })
        .unwrap_or_else(|| rt.current_default_working_directory());

    let should_auto_dispatch = req.auto_start_coordinator || !req.workers.is_empty();
    let source_ref = coordinator_thread_id
        .as_deref()
        .map(|tid| format!("thread:{tid}"));

    let created = Box::pin(crate::missions::lifecycle::create_mission(
        rt,
        CreateMissionRequest {
            title: Some(title),
            goal: goal.to_string(),
            mode: MissionMode::Swarm,
            source: Some(source),
            source_ref,
            idempotency_key: None,
            owner_agent_id: Some("jarvis".to_string()),
            coordinator_thread_id,
            working_directory: Some(working_directory),
            model: None,
            autonomy_tier: None,
            priority: None,
            budget: None,
            workers: req.workers,
            task_ids: Vec::new(),
            auto_start: should_auto_dispatch,
            metadata: json!({}),
        },
        None,
    ))
    .await?;

    if !should_auto_dispatch {
        let _ = crate::missions::lifecycle::activate_linked_swarm_mission(rt, &created.mission.id)
            .await?;
    }

    let swarm_id = created
        .mission
        .swarm_id
        .ok_or_else(|| anyhow!("swarm mission `{}` missing backing swarm", created.mission.id))?;

    get_swarm_detail(rt, &swarm_id)?
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` disappeared after creation"))
}

pub async fn stop_swarm(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
    reason: Option<&str>,
    next_status: Option<&str>,
) -> Result<Option<SwarmRecord>> {
    let Some(swarm) = rt.db.get_swarm(swarm_id)? else {
        return Ok(None);
    };

    let target_status = match next_status.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let norm = normalize_swarm_status(raw)?;
            if !matches!(norm, "paused" | "completed" | "failed") {
                return Err(anyhow!(
                    "invalid stop target status `{raw}`; expected paused, completed, or failed"
                ));
            }
            norm
        }
        None => "paused",
    };

    let previous_status = swarm.status.clone();
    let stop_reason = reason
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Swarm stopped.");

    let corr = swarm_correlation_context(rt, swarm.mission_id.as_deref());
    let pending_approvals = rt.db.list_approvals(true).unwrap_or_default();

    for w in &swarm.workers {
        if let Some(ref rid) = w.active_run_id {
            let _ = rt.cancel_run(rid, Some(stop_reason.to_string()));
        }
        let _ = rt.cancel_thread_runs(&w.thread_id, Some(stop_reason.to_string()));

        for approval in pending_approvals
            .iter()
            .filter(|a| a.thread_id == w.thread_id)
        {
            let _ = rt
                .resolve_approval(&approval.id, false, "once", Some(stop_reason.to_string()))
                .await;
        }

        if matches!(w.status.as_str(), "working" | "blocked" | "waiting") {
            if let Ok(Some(updated_worker)) = rt.db.update_swarm_worker_state(
                &w.id,
                Some("stopped"),
                Some(None),
                None,
                None,
            ) {
                let _ = rt.bus.publish(
                    BusEvent::new(
                        format!("swarm.{swarm_id}.worker"),
                        EventKind::SwarmWorkerUpdated,
                        Some(updated_worker.agent_id.clone()),
                        Some(updated_worker.thread_id.clone()),
                        None,
                        corr.clone(),
                        json!({ "swarm_id": swarm_id, "worker": updated_worker }),
                    )
                    .with_mission_id(swarm.mission_id.clone()),
                );
            }
        }
    }

    if target_status == "completed" {
        cleanup_completed_swarm_worktrees(rt, &swarm).await;
    }

    let _ = rt.db.update_swarm_status(swarm_id, target_status)?;

    let board_note = format!("[stopped] Swarm set to `{target_status}`: {stop_reason}");
    let _ = board::post_board_message_internal(
        rt,
        swarm_id,
        "coordinator",
        &board_note,
        "update",
        false,
        false,
    )
    .await;

    let refreshed = rt.db.get_swarm(swarm_id)?;
    if let Some(ref updated_swarm) = refreshed {
        let _ = rt.bus.publish(
            BusEvent::new(
                format!("swarm.{swarm_id}.updated"),
                EventKind::SwarmUpdated,
                None,
                updated_swarm.coordinator_thread_id.clone(),
                None,
                corr,
                json!({ "swarm": updated_swarm }),
            )
            .with_mission_id(updated_swarm.mission_id.clone()),
        );
        if matches!(target_status, "completed" | "failed") {
            let worker_ids: Vec<String> = updated_swarm.workers.iter().map(|w| w.id.clone()).collect();
            rt.mission_coord.prune_swarm(swarm_id, &worker_ids);
        }
        if target_status == "completed" && previous_status != "completed" {
            let _ = archive_completed_swarm(rt, updated_swarm);
        }
        if let Some(ref mid) = updated_swarm.mission_id {
            if matches!(target_status, "completed" | "failed") {
                propagate_swarm_terminal_to_mission(
                    rt,
                    updated_swarm,
                    mid,
                    target_status,
                    Some(stop_reason),
                )
                .await;
            }
        }
    }

    Ok(refreshed)
}

async fn cleanup_completed_swarm_worktrees(rt: &Arc<AgentRuntime>, swarm: &SwarmRecord) {
    let base_workdir = swarm
        .working_directory
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| rt.current_default_working_directory());

    let workers = rt
        .db
        .list_swarm_workers(&swarm.id)
        .unwrap_or_else(|_| swarm.workers.clone());

    for worker in &workers {
        if worker.workspace_mode != "worktree" {
            continue;
        }
        if !matches!(worker.status.as_str(), "done" | "stopped") {
            continue;
        }
        if let Some(ref wt) = worker.worktree_path {
            // Non-forced removal preserves any worktree with uncommitted local changes.
            if worktrees::remove_git_worktree(Some(&base_workdir), wt, false).await {
                let _ = rt.db.update_swarm_worker_worktree(
                    &worker.id,
                    None,
                    Some(&base_workdir),
                );
            }
        }
    }
}

async fn propagate_swarm_terminal_to_mission(
    rt: &Arc<AgentRuntime>,
    swarm: &SwarmRecord,
    mission_id: &str,
    target_status: &str,
    reason: Option<&str>,
) {
    let Ok(Some(mission)) = rt.db.get_mission(mission_id) else {
        return;
    };
    if !mission.status.is_active() {
        return;
    }

    // Ensure valid state-machine transition from `Queued` / `WaitingApproval` / `WaitingInput`
    // before transitioning into `Completed` or `Failed`.
    if mission.status != MissionStatus::Running {
        let _ = rt.db.transition_mission_status(
            mission_id,
            MissionStatus::Running,
            Some(None),
            None,
            None,
            None,
        );
    }

    match target_status {
        "completed" => {
            let summary = reason
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    rt.db
                        .list_latest_swarm_messages(&swarm.id, None, 50)
                        .ok()
                        .and_then(|msgs| {
                            msgs.into_iter()
                                .rev()
                                .find(|m| m.kind == "done" || m.content.contains("[done]"))
                                .map(|m| truncate_summary(&m.content, 400))
                        })
                })
                .unwrap_or_else(|| "Swarm completed.".to_string());
            if let Err(err) = Box::pin(crate::missions::lifecycle::complete_mission(
                rt,
                mission_id,
                CompleteMissionRequest {
                    summary: Some(summary),
                    accept_partial: false,
                },
            ))
            .await
            {
                warn!(
                    swarm_id = %swarm.id,
                    mission_id = %mission_id,
                    %err,
                    "Failed to propagate completed swarm status to parent mission"
                );
            }
        }
        "failed" => {
            let fail_reason = reason
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Swarm failed.")
                .to_string();
            if let Err(err) = Box::pin(crate::missions::lifecycle::fail_mission(
                rt,
                mission_id,
                FailMissionRequest {
                    reason: Some(fail_reason),
                },
            ))
            .await
            {
                warn!(
                    swarm_id = %swarm.id,
                    mission_id = %mission_id,
                    %err,
                    "Failed to propagate failed swarm status to parent mission"
                );
            }
        }
        _ => {}
    }
}

pub async fn update_swarm_status(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
    status: &str,
) -> Result<Option<SwarmRecord>> {
    let normalized = normalize_swarm_status(status)?;
    let existing = rt.db.get_swarm(swarm_id)?;
    let previous_status = existing.as_ref().map(|s| s.status.clone());
    let corr = swarm_correlation_context(
        rt,
        existing.as_ref().and_then(|s| s.mission_id.as_deref()),
    );

    if let Some(ref current_swarm) = existing {
        if normalized == "active" {
            if let Some(ref mid) = current_swarm.mission_id {
                if let Some(mission) = rt.db.get_mission(mid)? {
                    if !mission.status.is_active() {
                        return Err(anyhow!(
                            "cannot activate swarm `{swarm_id}` while parent mission `{mid}` is `{}`; resume the mission first",
                            mission.status.as_str()
                        ));
                    }
                }
            }
        }
        if matches!(normalized, "paused" | "completed" | "failed") {
            let cancel_reason = format!("Swarm status changed to `{normalized}`.");
            let pending_approvals = rt.db.list_approvals(true).unwrap_or_default();
            for w in &current_swarm.workers {
                if !matches!(w.status.as_str(), "working" | "blocked") {
                    continue;
                }
                if let Some(ref rid) = w.active_run_id {
                    let _ = rt.cancel_run(rid, Some(cancel_reason.clone()));
                }
                let _ = rt.cancel_thread_runs(&w.thread_id, Some(cancel_reason.clone()));
                for approval in pending_approvals
                    .iter()
                    .filter(|a| a.thread_id == w.thread_id)
                {
                    let _ = rt
                        .resolve_approval(&approval.id, false, "once", Some(cancel_reason.clone()))
                        .await;
                }
                if let Ok(Some(updated_worker)) = rt.db.update_swarm_worker_state(
                    &w.id,
                    Some("stopped"),
                    Some(None),
                    None,
                    None,
                ) {
                    let _ = rt.bus.publish(
                        BusEvent::new(
                            format!("swarm.{swarm_id}.worker"),
                            EventKind::SwarmWorkerUpdated,
                            Some(updated_worker.agent_id.clone()),
                            Some(updated_worker.thread_id.clone()),
                            None,
                            corr.clone(),
                            json!({ "swarm_id": swarm_id, "worker": updated_worker }),
                        )
                        .with_mission_id(current_swarm.mission_id.clone()),
                    );
                }
            }
        }
        if normalized == "completed" {
            cleanup_completed_swarm_worktrees(rt, current_swarm).await;
        }
    }

    let _ = rt.db.update_swarm_status(swarm_id, normalized)?;
    let updated = rt.db.get_swarm(swarm_id)?;
    if let Some(ref swarm) = updated {
        let _ = rt.bus.publish(
            BusEvent::new(
                format!("swarm.{swarm_id}.updated"),
                EventKind::SwarmUpdated,
                None,
                swarm.coordinator_thread_id.clone(),
                None,
                corr,
                json!({ "swarm": swarm }),
            )
            .with_mission_id(swarm.mission_id.clone()),
        );
        if matches!(normalized, "completed" | "failed") {
            let worker_ids: Vec<String> = swarm.workers.iter().map(|w| w.id.clone()).collect();
            rt.mission_coord.prune_swarm(swarm_id, &worker_ids);
        }
        if normalized == "completed" && previous_status.as_deref() != Some("completed") {
            // Best-effort compounding memory: never fail the status update.
            let _ = archive_completed_swarm(rt, swarm);
        }
        if let Some(ref mid) = swarm.mission_id {
            if matches!(normalized, "completed" | "failed") {
                propagate_swarm_terminal_to_mission(rt, swarm, mid, normalized, None).await;
            }
        }
    }
    Ok(updated)
}

/// Build a concise Markdown digest of a swarm's goal, workers, and final board summaries.
pub fn build_swarm_digest_markdown(swarm: &SwarmRecord, messages: &[SwarmMessageRecord]) -> String {
    fn clip(s: &str, max: usize) -> String {
        let t = s.trim();
        if t.chars().count() <= max {
            t.to_string()
        } else {
            let mut out: String = t.chars().take(max).collect();
            out.push('…');
            out
        }
    }

    let mut md = String::new();
    md.push_str(&format!("**Swarm ID:** `{}`  \n", swarm.id));
    md.push_str(&format!("**Status:** {}  \n", swarm.status));
    if let Some(ref wd) = swarm.working_directory {
        md.push_str(&format!("**Working directory:** `{wd}`  \n"));
    }
    md.push_str(&format!(
        "**Started:** {} · **Finished:** {}\n\n",
        swarm.created_at.format("%Y-%m-%d %H:%M UTC"),
        swarm.updated_at.format("%Y-%m-%d %H:%M UTC")
    ));

    md.push_str("## Goal\n\n");
    md.push_str(&clip(&swarm.goal, 2000));
    md.push_str("\n\n");

    md.push_str("## Workers\n\n");
    if swarm.workers.is_empty() {
        md.push_str("_No workers were added._\n");
    }
    for w in &swarm.workers {
        let model = w
            .model
            .as_deref()
            .map(|m| format!(", model `{m}`"))
            .unwrap_or_default();
        md.push_str(&format!(
            "- **{}** (`{}`, {}{}) — {}",
            w.roster_name, w.agent_id, w.role, model, w.status
        ));
        if let Some(ref summary) = w.last_summary {
            if !summary.trim().is_empty() {
                md.push_str(&format!(": {}", clip(summary, 300).replace('\n', " ")));
            }
        }
        md.push('\n');
    }
    md.push('\n');

    let done: Vec<&SwarmMessageRecord> = messages
        .iter()
        .filter(|m| m.kind == "done" || m.content.contains("[done]"))
        .collect();
    let selected: Vec<&SwarmMessageRecord> = if done.is_empty() {
        let skip = messages.len().saturating_sub(5);
        messages.iter().skip(skip).collect()
    } else {
        let skip = done.len().saturating_sub(10);
        done.into_iter().skip(skip).collect()
    };
    md.push_str("## Final Board Summaries\n\n");
    if selected.is_empty() {
        md.push_str("_No board messages were posted._\n");
    }
    for m in selected {
        md.push_str(&format!(
            "- **#{} {}** ({}): {}\n",
            m.seq,
            m.sender,
            m.kind,
            clip(&m.content, 600).replace('\n', " ")
        ));
    }
    md
}

fn archive_completed_swarm(rt: &Arc<AgentRuntime>, swarm: &SwarmRecord) -> Result<String> {
    let messages = rt
        .db
        .list_latest_swarm_messages(&swarm.id, None, 500)
        .unwrap_or_default();
    let digest = build_swarm_digest_markdown(swarm, &messages);
    let short_id: String = swarm.id.chars().take(8).collect();
    let title_part = if swarm.title.trim().is_empty() {
        "swarm".to_string()
    } else {
        swarm.title.trim().to_string()
    };
    let title_slug: String = title_part.chars().take(32).collect();
    let slug_prefix = format!("swarm-{title_slug}-{short_id}");
    let title = format!("Swarm Outcome: {title_part}");
    let source = format!("swarm:{}", swarm.id);
    match rt.kb.archive_digest_to_raw(&slug_prefix, &title, &source, &digest) {
        Ok(path) => {
            rt.bus.publish_ephemeral(
                BusEvent::new(
                    "control_plane.kb_updated",
                    EventKind::CustomTopic,
                    None,
                    swarm.coordinator_thread_id.clone(),
                    None,
                    swarm_correlation_context(rt, swarm.mission_id.as_deref()),
                    json!({ "path": path, "title": title, "source": "swarm_archive" }),
                )
                .with_mission_id(swarm.mission_id.clone()),
            );
            Ok(path)
        }
        Err(err) => {
            warn!(swarm_id = %swarm.id, %err, "Failed to archive completed swarm digest");
            Err(err)
        }
    }
}

pub async fn delete_swarm(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
) -> Result<Option<SwarmRecord>> {
    let Some(existing) = rt.db.get_swarm(swarm_id)? else {
        return Ok(None);
    };
    let corr = swarm_correlation_context(rt, existing.mission_id.as_deref());

    if let Some(ref mid) = existing.mission_id {
        if let Ok(Some(mission)) = rt.db.get_mission(mid) {
            if mission.status.is_active() {
                let _ = Box::pin(crate::missions::lifecycle::cancel_mission(
                    rt,
                    mid,
                    CancelMissionRequest {
                        reason: Some("Backing swarm deleted.".to_string()),
                    },
                ))
                .await;
            } else {
                crate::missions::budget::stop_mission_budget_watchdog(rt, mid);
            }
        }
    }

    for worker in &existing.workers {
        if let Some(ref rid) = worker.active_run_id {
            let _ = rt.cancel_run(rid, Some("Swarm deleted.".to_string()));
        }
        let _ = rt.cancel_thread_runs(&worker.thread_id, Some("Swarm deleted.".to_string()));
        if worker.workspace_mode == "worktree" {
            if let Some(ref wt) = worker.worktree_path {
                worktrees::remove_git_worktree(existing.working_directory.as_deref(), wt, true)
                    .await;
            }
        }
    }

    let deleted = rt.db.delete_swarm(swarm_id)?;
    if deleted.is_some() {
        let worker_ids: Vec<String> = existing.workers.iter().map(|w| w.id.clone()).collect();
        rt.mission_coord.prune_swarm(swarm_id, &worker_ids);
        for worker in &existing.workers {
            if existing.coordinator_thread_id.as_deref() == Some(worker.thread_id.as_str()) {
                continue;
            }
            if let Ok(Some(thread)) = rt.db.get_thread(&worker.thread_id) {
                if let Some(ref sid) = thread.harness_session_id {
                    if let Err(err) = rt.harness.delete_session(sid).await {
                        warn!(
                            swarm_id = %swarm_id,
                            thread_id = %worker.thread_id,
                            session_id = %sid,
                            %err,
                            "Failed to delete harness session for deleted swarm worker thread"
                        );
                    }
                }
            }
            let _ = rt.db.delete_thread(&worker.thread_id);
            crate::attachment_store::delete_thread_attachments(
                &rt.cfg.daemon.db_path,
                &worker.thread_id,
            );
        }
        let _ = rt.bus.publish(
            BusEvent::new(
                format!("swarm.{swarm_id}.updated"),
                EventKind::SwarmUpdated,
                None,
                existing.coordinator_thread_id.clone(),
                None,
                corr,
                json!({ "swarm_id": swarm_id, "deleted": true }),
            )
            .with_mission_id(existing.mission_id.clone()),
        );
    }
    Ok(deleted)
}

fn truncate_summary(raw: &str, max_chars: usize) -> String {
    let compact = raw.trim();
    if compact.chars().count() <= max_chars {
        return compact.to_string();
    }
    let head: String = compact.chars().take(max_chars).collect();
    format!("{head}…")
}

fn normalize_worker_lookup(raw: &str) -> &str {
    raw.trim().trim_start_matches('@').trim()
}
