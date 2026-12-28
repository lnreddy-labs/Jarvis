//! Swarm worker lifecycle: roster sanitization, capability resolution, spawning,
//! stopping, retrying, and live model switching.

use super::board::{parse_swarm_mentions, post_board_message, post_board_message_internal};
use super::dispatch::dispatch_next_waiting_worker;
use super::{normalize_worker_lookup, swarm_correlation_context};
use super::worktrees::{create_git_worktree, remove_git_worktree};
use crate::db::missions::NewMissionStepParams;
use crate::db::CreateThreadOptions;
use crate::missions::budget::check_preflight_budget;
use crate::missions::lifecycle::emit_mission_step_updated;
use crate::state::AgentRuntime;
use crate::workforce::{resolve_for_ephemeral_worker, EffectiveCapabilitySpec};
use anyhow::{anyhow, Result};
use jarvis_core::{
    AddSwarmWorkerRequest, ArchetypeId, AutonomyTier, BusEvent, EventKind,
    MissionStepKind, MissionStepStatus, SwarmRecord, SwarmWorkerRecord,
};
use serde_json::json;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Normalizes a requested swarm worker roster name into lowercase `[a-z0-9_-]`,
/// max 24 characters, avoiding reserved names `"all"` and `"user"`.
pub fn sanitize_roster_name(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = false;

    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            out.push(ch);
            prev_sep = false;
        } else if (ch == '-' || ch == '_' || ch.is_whitespace()) && !out.is_empty() && !prev_sep {
            out.push(if ch == '_' { '_' } else { '-' });
            prev_sep = true;
        }
    }

    let mut trimmed = out
        .trim_matches(|c: char| !c.is_ascii_alphanumeric())
        .to_string();

    if trimmed.len() > 24 {
        trimmed.truncate(24);
        trimmed = trimmed
            .trim_end_matches(|c: char| !c.is_ascii_alphanumeric())
            .to_string();
    }

    match trimmed.as_str() {
        "" => "worker".to_string(),
        "all" => "worker-all".to_string(),
        "user" => "worker-user".to_string(),
        _ => trimmed,
    }
}

/// Resolves the narrowed `EffectiveCapabilitySpec` for an ephemeral swarm worker.
/// Security invariant: NEVER falls back to `jarvis` when `requested_agent_id` is omitted or `"jarvis"`;
/// instead narrows against the worker's `ArchetypeId` (defaulting to `Analyst`) and parent Mission tier.
pub fn resolve_worker_capability_spec(
    rt: &AgentRuntime,
    swarm: &SwarmRecord,
    roster_name: &str,
    requested_agent_id: Option<&str>,
    requested_archetype: Option<ArchetypeId>,
    worker_workdir: &str,
    workspace_is_worktree: bool,
) -> (Option<ArchetypeId>, EffectiveCapabilitySpec) {
    let base_specialist = requested_agent_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("jarvis"))
        .and_then(|id| rt.get_agent(id).ok());

    let parent_mission = swarm
        .mission_id
        .as_deref()
        .and_then(|mid| rt.db.get_mission(mid).ok().flatten());

    let guardrails = rt.guardrails_config();
    let parent_tier = parent_mission
        .as_ref()
        .map(|m| m.autonomy_tier)
        .or_else(|| {
            swarm
                .coordinator_thread_id
                .as_deref()
                .and_then(|tid| rt.db.get_thread(tid).ok().flatten())
                .map(|t| AutonomyTier::from_legacy_permission_mode(&t.permission_mode))
        })
        .unwrap_or(AutonomyTier::Recommend);

    let parent_allowed_mcps: Vec<String> = swarm
        .coordinator_thread_id
        .as_deref()
        .and_then(|tid| rt.db.get_thread(tid).ok().flatten())
        .map(|t| t.enabled_mcp_servers)
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| rt.default_chat_mcp_names());

    let globally_enabled = rt.default_chat_mcp_names();
    let effective_archetype = requested_archetype
        .or_else(|| base_specialist.as_ref().and_then(|a| a.meta.archetype))
        .unwrap_or(ArchetypeId::Analyst);

    let mission_key = swarm
        .mission_id
        .as_deref()
        .unwrap_or(swarm.id.as_str());
    let budget = parent_mission
        .as_ref()
        .map(|m| m.budget.clone())
        .unwrap_or_else(|| guardrails.default_mission_budget.clone());

    let spec = resolve_for_ephemeral_worker(
        mission_key,
        roster_name,
        roster_name,
        base_specialist.as_ref(),
        Some(effective_archetype),
        parent_tier,
        None,
        &parent_allowed_mcps,
        &globally_enabled,
        PathBuf::from(worker_workdir),
        workspace_is_worktree,
        budget,
        rt.live_memory
            .read()
            .map(|m| m.proactive_wiki_recall)
            .unwrap_or(true),
        false,
    );

    (Some(effective_archetype), spec)
}

pub async fn add_worker(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
    req: AddSwarmWorkerRequest,
) -> Result<SwarmWorkerRecord> {
    let swarm = rt
        .db
        .get_swarm(swarm_id)?
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` not found"))?;

    // Stage 1 Pre-Flight Budget Gate when linked to a parent Mission
    if let Some(ref mid) = swarm.mission_id {
        check_preflight_budget(rt, mid).await?;
    }

    let base_name = sanitize_roster_name(&req.roster_name);
    let existing_names: HashSet<String> = swarm
        .workers
        .iter()
        .map(|w| w.roster_name.to_ascii_lowercase())
        .collect();
    if existing_names.contains(&base_name) {
        return Err(anyhow!(
            "worker `@{base_name}` already exists in swarm `{swarm_id}`"
        ));
    }

    let resolved_agent = req
        .agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|id| rt.get_agent(id).ok())
        .or_else(|| rt.get_agent("jarvis").ok());

    let resolved_agent_id = resolved_agent
        .as_ref()
        .map(|a| a.meta.id.clone())
        .unwrap_or_else(|| "jarvis".to_string());

    let role = req
        .role
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| resolved_agent.as_ref().map(|a| a.meta.name.clone()))
        .unwrap_or_else(|| "worker".to_string());

    let base_workdir = swarm
        .working_directory
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| rt.current_default_working_directory());

    let requested_ws = req
        .workspace_mode
        .as_deref()
        .map(str::trim)
        .unwrap_or("inherit")
        .to_ascii_lowercase();

    let (workspace_mode, worktree_path, base_commit_sha) = if requested_ws == "worktree" {
        let (wt, base_sha) = create_git_worktree(&base_workdir, swarm_id, &base_name)
            .await
            .map_err(|err| {
                anyhow!(
                    "failed to create isolated git worktree for `@{base_name}` (refusing to silently downgrade to shared `inherit` workspace): {err}"
                )
            })?;
        ("worktree".to_string(), Some(wt), Some(base_sha))
    } else {
        ("inherit".to_string(), None, None)
    };

    let worker_workdir = worktree_path.clone().unwrap_or(base_workdir);
    let effective_model = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| resolved_agent.as_ref().and_then(|a| a.meta.model.clone()));

    let (effective_archetype, capability_spec) = resolve_worker_capability_spec(
        rt,
        &swarm,
        &base_name,
        req.agent_id.as_deref(),
        req.archetype,
        &worker_workdir,
        workspace_mode == "worktree",
    );

    let permission_mode = if swarm.mission_id.is_some() || req.archetype.is_some() {
        capability_spec.legacy_permission_mode.clone()
    } else {
        swarm
            .coordinator_thread_id
            .as_deref()
            .and_then(|tid| rt.db.get_thread(tid).ok().flatten())
            .map(|t| t.permission_mode)
            .filter(|m| !m.trim().is_empty())
            .or_else(|| {
                resolved_agent
                    .as_ref()
                    .and_then(|a| a.meta.permission_mode.clone())
            })
            .unwrap_or_else(|| capability_spec.legacy_permission_mode.clone())
    };

    let default_mcp = if swarm.mission_id.is_some() || req.archetype.is_some() {
        capability_spec.allowed_mcp_servers.clone()
    } else {
        resolved_agent
            .as_ref()
            .filter(|a| !a.meta.mcp_servers.is_empty())
            .map(|a| a.meta.mcp_servers.clone())
            .unwrap_or_else(|| rt.default_chat_mcp_names())
    };

    let worker_thread = rt.db.create_thread_with_options(
        &resolved_agent_id,
        &format!("[Swarm] {} · @{base_name}", swarm.title),
        CreateThreadOptions {
            harness: None,
            working_directory: Some(worker_workdir.clone()),
            permission_mode: Some(permission_mode),
            agent_mode: Some("autopilot".to_string()),
            enabled_mcp_servers: Some(default_mcp.clone()),
            model: effective_model.clone(),
        },
        Some(&worker_workdir),
        &default_mcp,
    )?;

    let mut worker = rt.db.add_swarm_worker_with_archetype(
        swarm_id,
        &base_name,
        &resolved_agent_id,
        effective_archetype,
        &role,
        effective_model.as_deref(),
        &workspace_mode,
        worktree_path.as_deref(),
        &worker_thread.id,
    )?;

    if let Some(ref sha) = base_commit_sha {
        rt.db
            .set_swarm_worker_base_commit_sha(&worker.id, Some(sha.as_str()))?;
        worker.base_commit_sha = Some(sha.clone());
    }

    let corr = swarm_correlation_context(rt, swarm.mission_id.as_deref());

    // Record corresponding MissionStep when linked to a Mission
    if let Some(ref mid) = swarm.mission_id {
        let next_idx = rt
            .db
            .list_mission_steps(mid)
            .map(|list| list.iter().map(|s| s.step_index).max().unwrap_or(0) + 1)
            .unwrap_or(1);
        if let Ok(step) = rt.db.create_mission_step(NewMissionStepParams {
            mission_id: mid.clone(),
            step_index: next_idx,
            step_kind: MissionStepKind::Worker,
            title: format!("Worker @{} ({})", worker.roster_name, worker.role),
            agent_id: worker.agent_id.clone(),
            archetype: worker.archetype,
            roster_name: Some(worker.roster_name.clone()),
            status: MissionStepStatus::Pending,
            thread_id: Some(worker.thread_id.clone()),
            run_id: None,
            swarm_worker_id: Some(worker.id.clone()),
            model: worker.model.clone(),
        }) {
            emit_mission_step_updated(rt, mid, &step, &corr.correlation_id);
        }
    }

    let _ = rt.bus.publish(
        BusEvent::new(
            format!("swarm.{swarm_id}.worker"),
            EventKind::SwarmWorkerUpdated,
            Some(worker.agent_id.clone()),
            Some(worker.thread_id.clone()),
            None,
            corr,
            json!({ "swarm_id": swarm_id, "worker": worker }),
        )
        .with_mission_id(swarm.mission_id.clone()),
    );

    if let Some(brief) = req
        .brief
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let existing_mentions = parse_swarm_mentions(brief);
        let brief_content = if existing_mentions
            .iter()
            .any(|m| m == "all" || m.eq_ignore_ascii_case(&base_name))
        {
            brief.to_string()
        } else {
            format!("@{base_name} {brief}")
        };
        let _ = post_board_message(rt, swarm_id, "coordinator", &brief_content, "brief").await?;
        if let Ok(Some(refreshed)) = rt.db.get_swarm_worker(&worker.id) {
            return Ok(refreshed);
        }
    }

    Ok(worker)
}

pub async fn stop_worker(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
    worker_id_or_roster: &str,
) -> Result<SwarmWorkerRecord> {
    let swarm = rt
        .db
        .get_swarm(swarm_id)?
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` not found"))?;
    let worker = rt
        .db
        .find_swarm_worker(swarm_id, worker_id_or_roster)?
        .ok_or_else(|| anyhow!("worker `{worker_id_or_roster}` not found in swarm `{swarm_id}`"))?;

    if let Some(ref rid) = worker.active_run_id {
        let _ = rt.cancel_run(rid, Some("Swarm worker stopped.".to_string()));
    }
    let _ = rt.cancel_thread_runs(&worker.thread_id, Some("Swarm worker stopped.".to_string()));

    let base_workdir = swarm
        .working_directory
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| rt.current_default_working_directory());

    // Clean up git worktree on stop when safe (non-forced: preserves uncommitted work)
    if worker.workspace_mode == "worktree" {
        if let Some(ref wt) = worker.worktree_path {
            if remove_git_worktree(Some(&base_workdir), wt, false).await {
                let _ = rt
                    .db
                    .update_swarm_worker_worktree(&worker.id, None, Some(&base_workdir));
            }
        }
    }

    let updated = rt
        .db
        .update_swarm_worker_state(&worker.id, Some("stopped"), Some(None), None, None)?
        .ok_or_else(|| anyhow!("worker `{}` disappeared", worker.id))?;

    let corr = swarm_correlation_context(rt, swarm.mission_id.as_deref());
    let _ = rt.bus.publish(
        BusEvent::new(
            format!("swarm.{swarm_id}.worker"),
            EventKind::SwarmWorkerUpdated,
            Some(updated.agent_id.clone()),
            Some(updated.thread_id.clone()),
            None,
            corr,
            json!({ "swarm_id": swarm_id, "worker": updated }),
        )
        .with_mission_id(swarm.mission_id.clone()),
    );

    // Freeing a per-mission `max_workers` slot must wake any queued waiting peer.
    dispatch_next_waiting_worker(rt, swarm_id).await;

    Ok(updated)
}

pub async fn retry_worker(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
    worker_id_or_roster: &str,
    extra_instruction: Option<&str>,
) -> Result<SwarmWorkerRecord> {
    let swarm = rt
        .db
        .get_swarm(swarm_id)?
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` not found"))?;
    let worker_key = normalize_worker_lookup(worker_id_or_roster);
    let worker = rt
        .db
        .find_swarm_worker(swarm_id, worker_key)?
        .ok_or_else(|| {
            anyhow!("worker `{worker_id_or_roster}` not found in swarm `{swarm_id}`")
        })?;

    // Guard: never revive or retry workers when the parent Mission is paused for budget,
    // interrupted, or terminal — caller must resume the Mission first.
    if let Some(ref mid) = swarm.mission_id {
        if let Some(mission) = rt.db.get_mission(mid)? {
            if !mission.status.is_active() {
                return Err(anyhow!(
                    "cannot retry worker in swarm `{swarm_id}` while parent mission `{mid}` is `{}`; resume the mission first",
                    mission.status.as_str()
                ));
            }
        }
        check_preflight_budget(rt, mid).await?;
    }

    let corr = swarm_correlation_context(rt, swarm.mission_id.as_deref());

    if swarm.status == "paused" || swarm.status == "failed" {
        if let Ok(Some(resumed)) = rt.db.update_swarm_status(swarm_id, "active") {
            let _ = rt.bus.publish(
                BusEvent::new(
                    format!("swarm.{swarm_id}.updated"),
                    EventKind::SwarmUpdated,
                    None,
                    resumed.coordinator_thread_id.clone(),
                    None,
                    corr.clone(),
                    json!({ "swarm": resumed }),
                )
                .with_mission_id(swarm.mission_id.clone()),
            );
        }
    }

    // If this is a worktree worker whose isolated worktree was previously cleaned up or deleted
    // on disk, cleanly recreate it and sync both `swarm_workers.worktree_path` and
    // `threads.working_directory` so revival never fails with ENOENT.
    if worker.workspace_mode == "worktree" {
        let existing_wt = worker
            .worktree_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let needs_recreate = existing_wt.is_none_or(|p| !Path::new(p).is_dir());
        if needs_recreate {
            let base_workdir = swarm
                .working_directory
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| rt.current_default_working_directory());
            let (recreated_wt, base_sha) =
                create_git_worktree(&base_workdir, swarm_id, &worker.roster_name)
                    .await
                    .map_err(|err| {
                        anyhow!(
                            "failed to recreate isolated git worktree for `@{}`: {err}",
                            worker.roster_name
                        )
                    })?;
            let _ = rt.db.update_swarm_worker_worktree(
                &worker.id,
                Some(&recreated_wt),
                Some(&recreated_wt),
            );
            let _ = rt
                .db
                .set_swarm_worker_base_commit_sha(&worker.id, Some(&base_sha));
        } else if let Some(wt) = existing_wt {
            let thread_needs_sync = rt
                .db
                .get_thread(&worker.thread_id)
                .ok()
                .flatten()
                .is_some_and(|t| t.working_directory.as_deref() != Some(wt));
            if thread_needs_sync {
                let _ = rt
                    .db
                    .update_swarm_worker_worktree(&worker.id, Some(wt), Some(wt));
            }
        }
    }

    // Clear `active_run_id` and reset to `"waiting"` BEFORE canceling the previous run so
    // the canceled run's watcher sees a stale `active_run_id` and cannot clobber the retry.
    let previous_run_id = worker.active_run_id.clone();
    if let Ok(Some(reset)) = rt.db.update_swarm_worker_state(
        &worker.id,
        Some("waiting"),
        Some(None),
        None,
        None,
    ) {
        let _ = rt.bus.publish(
            BusEvent::new(
                format!("swarm.{swarm_id}.worker"),
                EventKind::SwarmWorkerUpdated,
                Some(reset.agent_id.clone()),
                Some(reset.thread_id.clone()),
                None,
                corr,
                json!({ "swarm_id": swarm_id, "worker": reset }),
            )
            .with_mission_id(swarm.mission_id.clone()),
        );
    }

    if let Some(ref rid) = previous_run_id {
        let _ = rt.cancel_run(rid, Some("Retrying swarm worker.".to_string()));
    }
    let _ = rt.cancel_thread_runs(&worker.thread_id, Some("Retrying swarm worker.".to_string()));

    let content = match extra_instruction.map(str::trim).filter(|s| !s.is_empty()) {
        Some(instr) => {
            let existing = parse_swarm_mentions(instr);
            if existing
                .iter()
                .any(|m| m.eq_ignore_ascii_case(&worker.roster_name))
            {
                instr.to_string()
            } else {
                format!("@{} {instr}", worker.roster_name)
            }
        }
        None => format!(
            "@{} Please resume and complete your assigned task.",
            worker.roster_name
        ),
    };

    let _ = post_board_message(rt, swarm_id, "coordinator", &content, "user_steer").await?;

    rt.db
        .get_swarm_worker(&worker.id)?
        .ok_or_else(|| anyhow!("worker `{}` disappeared after retry", worker.id))
}

pub async fn set_worker_model(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
    worker_id_or_roster: &str,
    model: &str,
    reason: Option<&str>,
    resume: bool,
) -> Result<SwarmWorkerRecord> {
    let clean_model = model.trim();
    if clean_model.is_empty() {
        return Err(anyhow!("`model` must not be empty"));
    }

    let swarm = rt
        .db
        .get_swarm(swarm_id)?
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` not found"))?;
    let worker_key = normalize_worker_lookup(worker_id_or_roster);
    let worker = rt
        .db
        .find_swarm_worker(swarm_id, worker_key)?
        .ok_or_else(|| {
            anyhow!("worker `{worker_id_or_roster}` not found in swarm `{swarm_id}`")
        })?;

    let updated = rt
        .db
        .update_swarm_worker_model(&worker.id, clean_model)?
        .ok_or_else(|| anyhow!("worker `{}` disappeared", worker.id))?;

    let corr = swarm_correlation_context(rt, swarm.mission_id.as_deref());
    let _ = rt.bus.publish(
        BusEvent::new(
            format!("swarm.{swarm_id}.worker"),
            EventKind::SwarmWorkerUpdated,
            Some(updated.agent_id.clone()),
            Some(updated.thread_id.clone()),
            None,
            corr,
            json!({ "swarm_id": swarm_id, "worker": updated }),
        )
        .with_mission_id(swarm.mission_id.clone()),
    );

    let note = match reason.map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => format!(
            "Switched @{} model to `{}` ({})",
            updated.roster_name, clean_model, r
        ),
        None => format!("Switched @{} model to `{}`", updated.roster_name, clean_model),
    };
    let _ = post_board_message_internal(
        rt,
        swarm_id,
        "coordinator",
        &note,
        "update",
        false,
        false,
    )
    .await;

    if resume && matches!(updated.status.as_str(), "waiting" | "error" | "stopped") {
        if let Some(ref mid) = swarm.mission_id {
            if let Some(mission) = rt.db.get_mission(mid)? {
                if !mission.status.is_active() {
                    return Err(anyhow!(
                        "cannot resume worker in swarm `{swarm_id}` after model switch while parent mission `{mid}` is `{}`; resume the mission first",
                        mission.status.as_str()
                    ));
                }
            }
            check_preflight_budget(rt, mid).await?;
        }
        let resume_instr = format!(
            "@{} Model switched to `{}`. Please resume and complete your assigned task.",
            updated.roster_name, clean_model
        );
        return retry_worker(rt, swarm_id, &updated.id, Some(&resume_instr)).await;
    }

    Ok(updated)
}

pub async fn remove_worker(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
    worker_id_or_roster: &str,
    force: bool,
) -> Result<SwarmWorkerRecord> {
    let swarm = rt
        .db
        .get_swarm(swarm_id)?
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` not found"))?;
    let worker_key = normalize_worker_lookup(worker_id_or_roster);
    let worker = rt
        .db
        .find_swarm_worker(swarm_id, worker_key)?
        .ok_or_else(|| {
            anyhow!("worker `{worker_id_or_roster}` not found in swarm `{swarm_id}`")
        })?;

    if let Some(ref rid) = worker.active_run_id {
        let _ = rt.cancel_run(rid, Some("Swarm worker removed.".to_string()));
    }
    let _ = rt.cancel_thread_runs(&worker.thread_id, Some("Swarm worker removed.".to_string()));

    let pending_approvals = rt.db.list_approvals(true).unwrap_or_default();
    for approval in pending_approvals
        .iter()
        .filter(|a| a.thread_id == worker.thread_id)
    {
        let _ = rt
            .resolve_approval(
                &approval.id,
                false,
                "once",
                Some("Swarm worker removed.".to_string()),
            )
            .await;
    }

    if worker.workspace_mode == "worktree" {
        if let Some(ref wt) = worker.worktree_path {
            let _ = remove_git_worktree(swarm.working_directory.as_deref(), wt, force).await;
        }
    }

    let deleted = rt
        .db
        .delete_swarm_worker(&worker.id)?
        .ok_or_else(|| anyhow!("worker `{}` disappeared", worker.id))?;

    if swarm.coordinator_thread_id.as_deref() != Some(worker.thread_id.as_str()) {
        if let Ok(Some(thread)) = rt.db.get_thread(&worker.thread_id) {
            if let Some(ref sid) = thread.harness_session_id {
                if let Err(err) = rt.harness.delete_session(sid).await {
                    tracing::warn!(
                        swarm_id = %swarm_id,
                        thread_id = %worker.thread_id,
                        session_id = %sid,
                        %err,
                        "Failed to delete harness session for removed swarm worker thread"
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

    let corr = swarm_correlation_context(rt, swarm.mission_id.as_deref());
    if let Ok(Some(updated_swarm)) = rt.db.get_swarm(swarm_id) {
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
    }

    dispatch_next_waiting_worker(rt, swarm_id).await;

    Ok(deleted)
}
