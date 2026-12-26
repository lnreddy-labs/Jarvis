//! Phase 2 Mission Lifecycle Orchestration (`01-mission-schema.md` §3, §4).
//!
//! Owns:
//! - Single-agent execution (`MissionMode::Single`) with tracked `mission_steps`, `MissionBudgetWatchdog`,
//!   auto-deliverable synthesis on completion, and human-gate status synchronization.
//! - Swarm execution (`MissionMode::Swarm`) linked atomically with `missions::swarm`.
//! - `promote_thread`, `resume_mission`, `cancel_mission`, `fail_mission`, `complete_mission`, `delete_mission`.

use crate::db::missions::{NewMissionParams, NewMissionStepParams};
use crate::db::CreateThreadOptions;
use crate::missions::budget::{
    check_preflight_budget, spawn_mission_budget_watchdog, stop_mission_budget_watchdog,
};
use crate::missions::idempotency::{
    check_mission_idempotency, format_conflict_error, record_mission_idempotency,
    MissionIdempotencyOutcome,
};
use crate::harness::HarnessAttachment;
use crate::missions::swarm as mission_swarm;
use crate::state::{ActiveRunCancel, AgentRuntime, CancelReason};
use anyhow::{anyhow, Result};
use jarvis_core::{
    AddSwarmWorkerRequest, AgentDefinition, BusEvent, CancelMissionRequest, CompleteMissionRequest,
    CorrelationContext, CreateMissionDeliverableRequest, CreateMissionRequest,
    CreateMissionResponse, DeliverableKind, DeliverableStatus, EventKind, FailMissionRequest,
    MissionBudget, MissionMode, MissionRecord, MissionSource, MissionStatus, MissionStepKind,
    MissionStepRecord, MissionStepStatus, PromoteThreadToMissionRequest, ResumeMissionRequest,
    RunRecord, RunStatus, ThreadRecord, UpdateTaskRequest,
};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, watch};
use tracing::{info, warn};

fn correlation_from_metadata(metadata: &serde_json::Value) -> Option<CorrelationContext> {
    let correlation_id = metadata
        .get("correlation_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let hop_count = metadata
        .get("hop_count")
        .and_then(|v| v.as_u64())
        .map(|n| n.min(u8::MAX as u64) as u8)
        .unwrap_or(0);
    let causation_event_id = metadata
        .get("causation_event_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some(CorrelationContext {
        correlation_id,
        hop_count,
        causation_event_id,
    })
}

fn is_sqlite_unique_violation(err: &anyhow::Error) -> bool {
    for cause in err.chain() {
        if let Some(rusqlite::Error::SqliteFailure(code, _)) = cause.downcast_ref::<rusqlite::Error>()
        {
            if code.code == rusqlite::ErrorCode::ConstraintViolation
                && matches!(code.extended_code, 2067 | 1555)
            {
                return true;
            }
        }
    }
    err.to_string().contains("UNIQUE constraint failed")
}

fn prune_mission_coordination_state(
    rt: &AgentRuntime,
    mission_id: &str,
    swarm_id: Option<&str>,
) {
    rt.mission_coord.prune_mission(mission_id);
    if let Some(sid) = swarm_id {
        let worker_ids: Vec<String> = rt
            .db
            .list_swarm_workers(sid)
            .unwrap_or_default()
            .into_iter()
            .map(|w| w.id)
            .collect();
        rt.mission_coord.prune_swarm(sid, &worker_ids);
    }
}

/// Spawns an execution run bound directly to `mission_id` and optional `mission_step_id`,
/// registering `ActiveRunCancel.mission_id` so Stage 2 `MissionBudgetWatchdog` and
/// `cancel_mission` can abort the live Copilot SDK session cleanly.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_mission_run(
    rt: &Arc<AgentRuntime>,
    agent: AgentDefinition,
    thread: ThreadRecord,
    mission_id: &str,
    mission_step_id: Option<&str>,
    prompt: String,
    dry_run: bool,
    trigger_source: String,
    correlation: CorrelationContext,
    append_user_message: bool,
) -> Result<RunRecord> {
    spawn_mission_run_with_attachments(
        rt,
        agent,
        thread,
        mission_id,
        mission_step_id,
        prompt,
        Vec::new(),
        dry_run,
        trigger_source,
        correlation,
        append_user_message,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_mission_run_with_attachments(
    rt: &Arc<AgentRuntime>,
    agent: AgentDefinition,
    thread: ThreadRecord,
    mission_id: &str,
    mission_step_id: Option<&str>,
    prompt: String,
    attachments: Vec<HarnessAttachment>,
    dry_run: bool,
    trigger_source: String,
    correlation: CorrelationContext,
    append_user_message: bool,
) -> Result<RunRecord> {
    if append_user_message {
        let user_msg = rt.db.append_message_full(
            &thread.id,
            "user",
            &prompt,
            None,
            None,
            None,
            Vec::new(),
        )?;
        let _ = rt.bus.publish(
            BusEvent::new(
                format!("thread.{}.message", thread.id),
                EventKind::MessagePosted,
                Some(agent.meta.id.clone()),
                Some(thread.id.clone()),
                None,
                correlation.clone(),
                json!({ "message": user_msg }),
            )
            .with_mission_id(Some(mission_id.to_string())),
        );
    }

    let run = rt.db.create_run_for_mission(
        &agent.meta.id,
        &thread.id,
        Some(mission_id),
        mission_step_id,
        &correlation.correlation_id,
        &trigger_source,
        dry_run,
        correlation.hop_count,
    )?;

    let (cancel_tx, cancel_rx) = watch::channel::<Option<CancelReason>>(None);
    if let Ok(mut guard) = rt.active_cancels.write() {
        guard.insert(
            run.id.clone(),
            ActiveRunCancel {
                thread_id: thread.id.clone(),
                mission_id: Some(mission_id.to_string()),
                session_id: thread.harness_session_id.clone(),
                cancel_tx,
            },
        );
    }

    let rt_task = Arc::clone(rt);
    let run_for_task = run.clone();
    tokio::spawn(async move {
        rt_task
            .execute_started_run(
                agent,
                thread,
                run_for_task,
                prompt,
                attachments,
                dry_run,
                trigger_source,
                correlation,
                cancel_rx,
            )
            .await;
    });

    Ok(run)
}

/// Full Phase 2 `create_mission`:
/// 1. Validates goal & enforces atomic idempotency (SHA-256 payload match -> replay; mismatch -> conflict).
/// 2. Resolves owner specialist, budget defaults, autonomy tier, and coordinator thread.
/// 3. In `MissionMode::Swarm`, creates and links the backing `swarms` row atomically.
/// 4. Persists `missions` + `idempotency_records` + linked `tasks` + `mission_events(created)`.
/// 5. If `auto_start == true`, runs Stage 1 pre-flight budget check, starts Stage 2
///    `MissionBudgetWatchdog`, and launches `single` or `swarm` execution!
pub async fn create_mission(
    rt: &Arc<AgentRuntime>,
    req: CreateMissionRequest,
    idempotency_header: Option<&str>,
) -> Result<CreateMissionResponse> {
    let goal = req.goal.trim().to_string();
    if goal.is_empty() {
        return Err(anyhow!("mission `goal` cannot be empty"));
    }

    // 1. Idempotency check (SHA-256 payload conflict detection + replay)
    let idempotency_new: Option<(String, String)> =
        match check_mission_idempotency(&rt.db, &rt.mission_coord, &req, idempotency_header)? {
            Some(MissionIdempotencyOutcome::Replay { mission }) => {
                return Ok(CreateMissionResponse {
                    mission,
                    deduplicated: true,
                });
            }
            Some(MissionIdempotencyOutcome::Conflict {
                key,
                existing_mission_id,
            }) => {
                return Err(format_conflict_error(&key, &existing_mission_id));
            }
            Some(MissionIdempotencyOutcome::New { key, request_hash }) => Some((key, request_hash)),
            None => None,
        };

    let owner_agent_id = req
        .owner_agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("jarvis")
        .to_string();

    let owner_agent = rt.get_agent(&owner_agent_id).ok();
    let guardrails = rt.guardrails_config();
    let resolved_budget: MissionBudget = req.budget.clone().unwrap_or_else(|| {
        owner_agent
            .as_ref()
            .and_then(|a| a.meta.default_budget.as_ref())
            .map(|d| d.to_mission_budget(&guardrails.default_mission_budget))
            .unwrap_or_else(|| guardrails.default_mission_budget.clone())
    });

    let autonomy_tier = req.autonomy_tier.unwrap_or_else(|| {
        owner_agent
            .as_ref()
            .map(|a| a.resolved_autonomy_tier())
            .unwrap_or_default()
    });

    let title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| crate::db::derive_thread_title_from_prompt(&goal));

    let working_directory = req
        .working_directory
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| Some(rt.current_default_working_directory()));

    // Reuse or create coordinator thread
    let mut created_coordinator_thread_id: Option<String> = None;
    let coordinator_thread_id = match req
        .coordinator_thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(tid) => {
            if rt.db.get_thread(tid)?.is_none() {
                return Err(anyhow!("coordinator thread `{tid}` not found"));
            }
            Some(tid.to_string())
        }
        None => {
            let default_mcps = rt.default_chat_mcp_names();
            let thread_title = if title.starts_with("[Mission]")
                || title.starts_with("[Swarm]")
                || title.starts_with("Swarm:")
            {
                title.clone()
            } else if req.mode == MissionMode::Swarm {
                format!("[Swarm] {title}")
            } else {
                format!("[Mission] {title}")
            };
            let created = rt.db.create_thread_with_options(
                &owner_agent_id,
                &thread_title,
                CreateThreadOptions {
                    harness: None,
                    working_directory: working_directory.clone(),
                    permission_mode: Some(match autonomy_tier {
                        jarvis_core::AutonomyTier::Execute => "allow-all".to_string(),
                        _ => "manual".to_string(),
                    }),
                    agent_mode: Some("autopilot".to_string()),
                    enabled_mcp_servers: None,
                    model: req.model.clone(),
                },
                working_directory.as_deref(),
                &default_mcps,
            )?;
            created_coordinator_thread_id = Some(created.id.clone());
            Some(created.id)
        }
    };

    // For swarm mode, create the backing `swarms` row before `create_mission` so `create_mission`
    // atomically links BOTH `missions.swarm_id` and `swarms.mission_id`!
    let created_swarm_init = if req.mode == MissionMode::Swarm {
        let swarm = match rt.db.create_swarm(
            &title,
            &goal,
            coordinator_thread_id.as_deref(),
            working_directory.as_deref(),
        ) {
            Ok(s) => s,
            Err(err) => {
                if let Some(ref tid) = created_coordinator_thread_id {
                    let _ = rt.db.delete_thread(tid);
                }
                return Err(err);
            }
        };
        let init_msg = match rt
            .db
            .post_swarm_message(&swarm.id, "user", &[], &goal, "brief")
        {
            Ok(msg) => msg,
            Err(err) => {
                let _ = rt.db.delete_swarm(&swarm.id);
                if let Some(ref tid) = created_coordinator_thread_id {
                    let _ = rt.db.delete_thread(tid);
                }
                return Err(err);
            }
        };
        let _ = rt.db.set_swarm_coordinator_seen_seq(&swarm.id, init_msg.seq);
        Some((swarm, init_msg))
    } else {
        None
    };
    let swarm_id = created_swarm_init.as_ref().map(|(s, _)| s.id.clone());

    let correlation = correlation_from_metadata(&req.metadata)
        .unwrap_or_else(CorrelationContext::root);
    let effective_key = idempotency_new.as_ref().map(|(k, _)| k.clone());

    // Start in `Queued` first; if `auto_start` is true we transition cleanly `Queued -> Running`
    // after Stage 1 pre-flight passes (strictly respecting the state machine).
    let mut mission = match rt.db.create_mission(NewMissionParams {
        title,
        goal: goal.clone(),
        mode: req.mode,
        status: MissionStatus::Queued,
        source: req.source.unwrap_or(MissionSource::Chat),
        source_ref: req.source_ref.clone(),
        idempotency_key: effective_key.clone(),
        owner_agent_id: owner_agent_id.clone(),
        coordinator_thread_id: coordinator_thread_id.clone(),
        swarm_id,
        working_directory,
        model: req.model.clone(),
        autonomy_tier,
        priority: req.priority.clone().unwrap_or_else(|| "normal".to_string()),
        budget: resolved_budget,
        correlation_id: correlation.correlation_id.clone(),
        metadata: req.metadata.clone(),
    }) {
        Ok(m) => m,
        Err(err) => {
            // Clean up any backing swarm or coordinator thread created by this call before
            // recovering from a concurrent idempotency race or surfacing the error.
            if let Some((ref swarm, _)) = created_swarm_init {
                let _ = rt.db.delete_swarm(&swarm.id);
            }
            if let Some(ref tid) = created_coordinator_thread_id {
                let _ = rt.db.delete_thread(tid);
            }
            if effective_key.is_some() && is_sqlite_unique_violation(&err) {
                match check_mission_idempotency(&rt.db, &rt.mission_coord, &req, idempotency_header)? {
                    Some(MissionIdempotencyOutcome::Replay { mission }) => {
                        return Ok(CreateMissionResponse {
                            mission,
                            deduplicated: true,
                        });
                    }
                    Some(MissionIdempotencyOutcome::Conflict {
                        key,
                        existing_mission_id,
                    }) => {
                        return Err(format_conflict_error(&key, &existing_mission_id));
                    }
                    _ => {}
                }
            }
            return Err(err);
        }
    };

    if let Some((mut swarm, init_msg)) = created_swarm_init {
        swarm.mission_id = Some(mission.id.clone());
        let _ = rt.bus.publish(
            BusEvent::new(
                format!("swarm.{}.created", swarm.id),
                EventKind::SwarmCreated,
                None,
                swarm.coordinator_thread_id.clone(),
                None,
                correlation.clone(),
                json!({ "swarm": swarm }),
            )
            .with_mission_id(Some(mission.id.clone())),
        );
        let _ = rt.bus.publish(
            BusEvent::new(
                format!("swarm.{}.message", swarm.id),
                EventKind::SwarmMessagePosted,
                None,
                swarm.coordinator_thread_id.clone(),
                None,
                correlation.clone(),
                json!({ "swarm_id": swarm.id, "message": init_msg }),
            )
            .with_mission_id(Some(mission.id.clone())),
        );
    }

    if let Some((ref key, ref request_hash)) = idempotency_new {
        let _ = record_mission_idempotency(
            &rt.db,
            key,
            &mission.id,
            request_hash,
            guardrails.idempotency_ttl_secs,
        );
    }

    for task_id in &req.task_ids {
        let _ = rt.db.update_task(
            task_id,
            &UpdateTaskRequest {
                mission_id: Some(mission.id.clone()),
                ..Default::default()
            },
        );
    }

    let _ = rt.db.append_mission_event(
        &mission.id,
        "created",
        "user",
        None,
        Some(mission.status),
        None,
        None,
        &format!(
            "Mission `{}` created ({})",
            mission.title,
            mission.mode.as_str()
        ),
        json!({ "mode": mission.mode, "owner_agent_id": owner_agent_id }),
    );

    let _ = rt.bus.publish(
        BusEvent::new(
            format!("mission.{}.created", mission.id),
            EventKind::MissionCreated,
            Some(mission.owner_agent_id.clone()),
            mission.coordinator_thread_id.clone(),
            None,
            correlation.clone(),
            json!({ "mission": mission }),
        )
        .with_mission_id(Some(mission.id.clone())),
    );

    if req.auto_start {
        mission = start_or_dispatch_mission(
            rt,
            mission,
            req.workers,
            false,
            None,
            false,
        )
        .await?;
    }

    Ok(CreateMissionResponse {
        mission,
        deduplicated: false,
    })
}

/// Promotes an existing chat thread into a tracked `single` or `swarm` Mission, preserving
/// message history and linking `threads.mission_id` to the newly created Mission.
pub async fn promote_thread(
    rt: &Arc<AgentRuntime>,
    thread_id: &str,
    req: PromoteThreadToMissionRequest,
) -> Result<CreateMissionResponse> {
    let thread = rt
        .db
        .get_thread(thread_id)?
        .ok_or_else(|| anyhow!("thread `{thread_id}` not found"))?;

    if let Some(ref existing_mid) = thread.mission_id {
        if let Some(existing) = rt.db.get_mission(existing_mid)? {
            if !existing.status.is_terminal() {
                return Ok(CreateMissionResponse {
                    mission: existing,
                    deduplicated: true,
                });
            }
        }
    }

    let goal = req
        .goal
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            rt.db
                .get_latest_user_prompt_for_thread(thread_id)
                .ok()
                .flatten()
        })
        .unwrap_or_else(|| thread.title.clone());

    create_mission(
        rt,
        CreateMissionRequest {
            title: req.title.or_else(|| Some(thread.title.clone())),
            goal,
            mode: req.mode,
            source: Some(MissionSource::Chat),
            source_ref: Some(format!("thread:{thread_id}")),
            idempotency_key: None,
            owner_agent_id: req.owner_agent_id.or(Some(thread.agent_id)),
            coordinator_thread_id: Some(thread.id),
            working_directory: thread.working_directory,
            model: thread.model,
            autonomy_tier: None,
            priority: None,
            budget: req.budget,
            workers: req.workers,
            task_ids: Vec::new(),
            auto_start: req.auto_start,
            metadata: json!({ "promoted_from_thread": thread_id }),
        },
        None,
    )
    .await
}

/// Resumes a `queued`, `paused_budget`, or `interrupted` Mission:
/// - `paused_budget` strictly requires `budget_override` satisfying `satisfies_breach_override`.
/// - Runs Stage 1 pre-flight budget check before transitioning to `Running`.
/// - Launches Stage 2 `MissionBudgetWatchdog` and resumes `single` or `swarm` execution.
pub async fn resume_mission(
    rt: &Arc<AgentRuntime>,
    mission_id: &str,
    req: ResumeMissionRequest,
) -> Result<MissionRecord> {
    let current = rt
        .db
        .get_mission(mission_id)?
        .ok_or_else(|| anyhow!("mission `{mission_id}` not found"))?;

    if !current.status.is_resumable() {
        return Err(anyhow!(
            "mission `{mission_id}` in status `{}` cannot be resumed",
            current.status.as_str()
        ));
    }

    if current.status == MissionStatus::PausedBudget {
        if let Some(ref override_budget) = req.budget_override {
            if rt.guardrails_config().budgets_enabled {
                if let Some(ref breach) = current.budget_breach {
                    if !override_budget.satisfies_breach_override(breach) {
                        return Err(anyhow!(
                            "provided `budget_override` does not strictly raise breached dimension `{}`",
                            crate::missions::budget::dimension_label(breach.dimension)
                        ));
                    }
                }
            }
            let _ = rt.db.update_mission_fields(
                mission_id,
                None,
                None,
                None,
                None,
                None,
                Some(override_budget),
                None,
                None,
                None,
            )?;
            let _ = rt.db.append_mission_event(
                mission_id,
                "budget_override",
                "user",
                Some(current.status),
                None,
                None,
                None,
                "Mission budget raised for resume",
                json!({ "budget": override_budget }),
            );
        } else if rt.guardrails_config().budgets_enabled {
            return Err(anyhow!(
                "resuming a `paused_budget` mission requires `budget_override` raising the breached dimension"
            ));
        }
    } else if let Some(ref override_budget) = req.budget_override {
        let _ = rt.db.update_mission_fields(
            mission_id,
            None,
            None,
            None,
            None,
            None,
            Some(override_budget),
            None,
            None,
            None,
        )?;
    }

    let refreshed = rt
        .db
        .get_mission(mission_id)?
        .ok_or_else(|| anyhow!("mission `{mission_id}` disappeared"))?;

    start_or_dispatch_mission(
        rt,
        refreshed,
        Vec::new(),
        true,
        req.instruction,
        req.retry_interrupted_steps,
    )
    .await
}

/// Transitions a `queued` / `paused_budget` / `interrupted` mission to `Running` after passing
/// Stage 1 pre-flight budget check, spawns the Stage 2 `MissionBudgetWatchdog`, and launches
/// either `MissionMode::Single` or `MissionMode::Swarm` execution.
async fn start_or_dispatch_mission(
    rt: &Arc<AgentRuntime>,
    mission: MissionRecord,
    initial_workers: Vec<AddSwarmWorkerRequest>,
    is_resume: bool,
    resume_instruction: Option<String>,
    retry_interrupted_steps: bool,
) -> Result<MissionRecord> {
    // Stage 1 Pre-Flight Gate
    check_preflight_budget(rt, &mission.id).await?;

    let (prev, running) = rt.db.transition_mission_status(
        &mission.id,
        MissionStatus::Running,
        Some(None),
        Some(None),
        None,
        None,
    )?;

    let event_kind = if is_resume { "resumed" } else { "started" };
    let event_summary = if is_resume {
        resume_instruction
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Mission resumed")
    } else {
        "Mission started"
    };
    let _ = rt.db.append_mission_event(
        &running.id,
        event_kind,
        "user",
        Some(prev),
        Some(MissionStatus::Running),
        None,
        None,
        event_summary,
        json!({ "retry_interrupted_steps": retry_interrupted_steps }),
    );
    emit_mission_updated(rt, &running, Some(prev), event_summary);

    // Spawn Stage 2 Live MissionBudgetWatchdog
    spawn_mission_budget_watchdog(Arc::clone(rt), running.id.clone());
    // Watch mission bus transitions (including budget pauses & human waits) for parent-chat briefs
    spawn_parent_brief_observer(Arc::clone(rt), running.id.clone());

    match running.mode {
        MissionMode::Single => {
            if let Err(err) = launch_single_mission_turn(
                rt,
                &running,
                is_resume,
                resume_instruction.as_deref(),
            )
            .await
            {
                // Fail mission cleanly if owner agent/thread resolution fails at launch time
                let msg = format!("Failed to start mission run: {err}");
                stop_mission_budget_watchdog(rt, &running.id);
                if let Ok((p, failed)) = rt.db.transition_mission_status(
                    &running.id,
                    MissionStatus::Failed,
                    None,
                    None,
                    None,
                    Some(&msg),
                ) {
                    let _ = rt.db.append_mission_event(
                        &running.id,
                        "status_changed",
                        "system",
                        Some(p),
                        Some(MissionStatus::Failed),
                        None,
                        None,
                        &msg,
                        json!({}),
                    );
                    emit_mission_updated(rt, &failed, Some(p), &msg);
                    prune_mission_coordination_state(rt, &running.id, failed.swarm_id.as_deref());
                    return Ok(failed);
                }
                return Err(err);
            }
        }
        MissionMode::Swarm => {
            launch_swarm_mission(
                rt,
                &running,
                initial_workers,
                is_resume,
                resume_instruction.as_deref(),
                retry_interrupted_steps,
            )
            .await?;
        }
    }

    rt.db
        .get_mission(&running.id)?
        .ok_or_else(|| anyhow!("mission `{}` disappeared after launch", running.id))
}

async fn launch_single_mission_turn(
    rt: &Arc<AgentRuntime>,
    mission: &MissionRecord,
    is_resume: bool,
    resume_instruction: Option<&str>,
) -> Result<MissionStepRecord> {
    let agent = rt
        .get_agent(&mission.owner_agent_id)
        .or_else(|_| rt.get_agent("jarvis"))?;
    let coord_tid = mission
        .coordinator_thread_id
        .as_deref()
        .ok_or_else(|| anyhow!("mission `{}` has no coordinator_thread_id", mission.id))?;
    let thread = rt
        .db
        .get_thread(coord_tid)?
        .ok_or_else(|| anyhow!("coordinator thread `{coord_tid}` not found"))?;

    let existing_steps = rt.db.list_mission_steps(&mission.id).unwrap_or_default();
    let next_index = existing_steps
        .iter()
        .map(|s| s.step_index)
        .max()
        .unwrap_or(0)
        + 1;

    let step_title = if is_resume {
        format!("Resume execution (step {next_index})")
    } else {
        format!("Execute mission: {}", mission.title)
    };

    let step = rt.db.create_mission_step(NewMissionStepParams {
        mission_id: mission.id.clone(),
        step_index: next_index,
        step_kind: MissionStepKind::Turn,
        title: step_title,
        agent_id: agent.meta.id.clone(),
        archetype: agent.meta.archetype,
        roster_name: None,
        status: MissionStepStatus::Running,
        thread_id: Some(thread.id.clone()),
        run_id: None,
        swarm_worker_id: None,
        model: mission.model.clone().or_else(|| agent.meta.model.clone()),
    })?;

    let prompt = if is_resume {
        build_single_resume_prompt(rt, mission, resume_instruction)
    } else {
        format!(
            "[Mission `{}` (id: `{}`)]\nGoal: {}\n\nComplete the mission goal and deliver a clear, self-contained summary of your findings or results.",
            mission.title, mission.id, mission.goal
        )
    };

    let correlation = correlation_from_metadata(&mission.metadata).unwrap_or(CorrelationContext {
        correlation_id: mission.correlation_id.clone(),
        hop_count: 0,
        causation_event_id: None,
    });

    let run = spawn_mission_run(
        rt,
        agent.clone(),
        thread.clone(),
        &mission.id,
        Some(&step.id),
        prompt,
        false,
        if is_resume {
            "mission_resume".to_string()
        } else {
            "mission".to_string()
        },
        correlation.clone(),
        !is_resume,
    )?;

    let updated_step = rt
        .db
        .update_mission_step(
            &step.id,
            Some(MissionStepStatus::Running),
            Some(&run.id),
            0,
            None,
            None,
        )?
        .unwrap_or(step);

    emit_mission_step_updated(rt, &mission.id, &updated_step, &mission.correlation_id);

    // Spawn completion watcher for this single-mode mission run
    let rt_watch = Arc::clone(rt);
    let mission_id = mission.id.clone();
    let step_id = updated_step.id.clone();
    let run_id = run.id.clone();
    let thread_id = thread.id.clone();
    let agent_id = agent.meta.id.clone();
    let run_started_at = run.started_at;
    let mission_title = mission.title.clone();
    let corr_id = mission.correlation_id.clone();

    tokio::spawn(async move {
        let mut bus_rx = rt_watch.bus.subscribe();
        let mut interval = tokio::time::interval(Duration::from_millis(500));
        let mut last_step_status = MissionStepStatus::Running;
        let mut recorded_tool_calls: u32 = 0;

        let final_run = loop {
            if let Ok(Some(r)) = rt_watch.db.get_run(&run_id) {
                let observed_calls = u32::try_from(r.steps_taken).unwrap_or(u32::MAX);
                let delta = observed_calls.saturating_sub(recorded_tool_calls);
                match r.status {
                    RunStatus::Completed
                    | RunStatus::Failed
                    | RunStatus::Canceled
                    | RunStatus::Interrupted => break r,
                    RunStatus::WaitingApproval if last_step_status != MissionStepStatus::WaitingApproval => {
                        last_step_status = MissionStepStatus::WaitingApproval;
                        if let Ok(Some(st)) = rt_watch.db.update_mission_step(
                            &step_id,
                            Some(MissionStepStatus::WaitingApproval),
                            None,
                            delta,
                            Some("Waiting for approval"),
                            None,
                        ) {
                            recorded_tool_calls = recorded_tool_calls.saturating_add(delta);
                            emit_mission_step_updated(&rt_watch, &mission_id, &st, &corr_id);
                        }
                    }
                    RunStatus::WaitingInput if last_step_status != MissionStepStatus::WaitingInput => {
                        last_step_status = MissionStepStatus::WaitingInput;
                        if let Ok(Some(st)) = rt_watch.db.update_mission_step(
                            &step_id,
                            Some(MissionStepStatus::WaitingInput),
                            None,
                            delta,
                            Some("Waiting for user input"),
                            None,
                        ) {
                            recorded_tool_calls = recorded_tool_calls.saturating_add(delta);
                            emit_mission_step_updated(&rt_watch, &mission_id, &st, &corr_id);
                        }
                    }
                    RunStatus::Running
                        if last_step_status != MissionStepStatus::Running || delta > 0 =>
                    {
                        last_step_status = MissionStepStatus::Running;
                        if let Ok(Some(st)) = rt_watch.db.update_mission_step(
                            &step_id,
                            Some(MissionStepStatus::Running),
                            None,
                            delta,
                            None,
                            None,
                        ) {
                            recorded_tool_calls = recorded_tool_calls.saturating_add(delta);
                            emit_mission_step_updated(&rt_watch, &mission_id, &st, &corr_id);
                        }
                    }
                    _ => {}
                }
            } else {
                return;
            }

            tokio::select! {
                ev = bus_rx.recv() => {
                    if let Ok(event) = ev {
                        if event.run_id.as_deref() == Some(run_id.as_str())
                            && matches!(
                                event.kind,
                                EventKind::AgentRunCompleted
                                    | EventKind::AgentRunFailed
                                    | EventKind::AgentRunCanceled
                                    | EventKind::ApprovalRequested
                                    | EventKind::ApprovalDecided
                                    | EventKind::ClarificationRequested
                                    | EventKind::ClarificationAnswered
                            )
                        {
                            continue;
                        }
                    }
                }
                _ = interval.tick() => {}
            }
        };

        let Some(current_mission) = rt_watch.db.get_mission(&mission_id).ok().flatten() else {
            return;
        };
        let existing_step = rt_watch.db.get_mission_step(&step_id).ok().flatten();
        let step_already_terminal = existing_step.as_ref().is_some_and(|s| {
            matches!(
                s.status,
                MissionStepStatus::Completed
                    | MissionStepStatus::Failed
                    | MissionStepStatus::Canceled
            )
        });
        let already_counted = existing_step
            .as_ref()
            .map(|s| s.tool_calls_count)
            .unwrap_or(recorded_tool_calls)
            .max(recorded_tool_calls);
        let final_calls = u32::try_from(final_run.steps_taken).unwrap_or(u32::MAX);
        let final_delta = final_calls.saturating_sub(already_counted);

        match final_run.status {
            RunStatus::Completed => {
                let assistant_output = rt_watch
                    .latest_assistant_message_since(&thread_id, Some(run_started_at))
                    .map(|m| m.content)
                    .unwrap_or_default();
                let summary = if assistant_output.trim().is_empty() {
                    "Mission completed.".to_string()
                } else {
                    truncate_chars(&assistant_output, 400)
                };

                if !step_already_terminal {
                    if let Ok(Some(st)) = rt_watch.db.update_mission_step(
                        &step_id,
                        Some(MissionStepStatus::Completed),
                        None,
                        final_delta,
                        Some(&summary),
                        None,
                    ) {
                        emit_mission_step_updated(&rt_watch, &mission_id, &st, &corr_id);
                    }
                } else if final_delta > 0 {
                    if let Ok(Some(st)) = rt_watch.db.update_mission_step(
                        &step_id,
                        None,
                        None,
                        final_delta,
                        None,
                        None,
                    ) {
                        emit_mission_step_updated(&rt_watch, &mission_id, &st, &corr_id);
                    }
                }

                // Auto-record a final MarkdownReport deliverable when substantive output was produced
                if assistant_output.trim().chars().count() >= 40 {
                    let already_has_step_del = rt_watch
                        .db
                        .list_mission_deliverables(&crate::db::missions::DeliverableListFilter {
                            mission_id: Some(mission_id.clone()),
                            ..Default::default()
                        })
                        .map(|list| {
                            list.iter()
                                .any(|d| d.step_id.as_deref() == Some(step_id.as_str()))
                        })
                        .unwrap_or(false);
                    if !already_has_step_del {
                        if let Ok(del) = rt_watch.db.create_mission_deliverable(
                            &mission_id,
                            &CreateMissionDeliverableRequest {
                                step_id: Some(step_id.clone()),
                                run_id: Some(run_id.clone()),
                                thread_id: Some(thread_id.clone()),
                                agent_id: Some(agent_id.clone()),
                                kind: DeliverableKind::MarkdownReport,
                                title: format!("{mission_title} — Summary"),
                                summary: Some(summary.clone()),
                                content: Some(assistant_output.clone()),
                                file_path: None,
                                uri: None,
                                mime_type: Some("text/markdown".to_string()),
                                status: Some(DeliverableStatus::Ready),
                                metadata: json!({ "auto_captured": true }),
                            },
                        ) {
                            let _ = rt_watch.bus.publish(
                                BusEvent::new(
                                    format!("mission.{mission_id}.deliverable"),
                                    EventKind::MissionDeliverableCreated,
                                    del.agent_id.clone(),
                                    del.thread_id.clone(),
                                    del.run_id.clone(),
                                    CorrelationContext {
                                        correlation_id: corr_id.clone(),
                                        hop_count: 0,
                                        causation_event_id: None,
                                    },
                                    json!({ "mission_id": mission_id, "deliverable": del }),
                                )
                                .with_mission_id(Some(mission_id.clone())),
                            );
                        }
                    }
                }

                let _ = rt_watch.db.recompute_mission_usage(&mission_id);

                // Only transition mission to Completed if it is still active (not paused_budget/canceled)
                if current_mission.status.is_active() {
                    stop_mission_budget_watchdog(&rt_watch, &mission_id);
                    if let Ok((prev, completed)) = rt_watch.db.transition_mission_status(
                        &mission_id,
                        MissionStatus::Completed,
                        Some(None),
                        None,
                        Some(&summary),
                        None,
                    ) {
                        let _ = rt_watch.db.append_mission_event(
                            &mission_id,
                            "status_changed",
                            &agent_id,
                            Some(prev),
                            Some(MissionStatus::Completed),
                            Some(&run_id),
                            Some(&step_id),
                            &summary,
                            json!({}),
                        );
                        emit_mission_updated(&rt_watch, &completed, Some(prev), &summary);
                        prune_mission_coordination_state(
                            &rt_watch,
                            &mission_id,
                            completed.swarm_id.as_deref(),
                        );
                    }
                }
            }
            RunStatus::Failed => {
                let err_msg = final_run
                    .error
                    .clone()
                    .unwrap_or_else(|| "Mission run failed.".to_string());
                if !step_already_terminal {
                    if let Ok(Some(st)) = rt_watch.db.update_mission_step(
                        &step_id,
                        Some(MissionStepStatus::Failed),
                        None,
                        final_delta,
                        None,
                        Some(&err_msg),
                    ) {
                        emit_mission_step_updated(&rt_watch, &mission_id, &st, &corr_id);
                    }
                } else if final_delta > 0 {
                    if let Ok(Some(st)) = rt_watch.db.update_mission_step(
                        &step_id,
                        None,
                        None,
                        final_delta,
                        None,
                        None,
                    ) {
                        emit_mission_step_updated(&rt_watch, &mission_id, &st, &corr_id);
                    }
                }
                let _ = rt_watch.db.recompute_mission_usage(&mission_id);
                if current_mission.status.is_active() {
                    stop_mission_budget_watchdog(&rt_watch, &mission_id);
                    if let Ok((prev, failed)) = rt_watch.db.transition_mission_status(
                        &mission_id,
                        MissionStatus::Failed,
                        None,
                        None,
                        None,
                        Some(&err_msg),
                    ) {
                        let _ = rt_watch.db.append_mission_event(
                            &mission_id,
                            "status_changed",
                            &agent_id,
                            Some(prev),
                            Some(MissionStatus::Failed),
                            Some(&run_id),
                            Some(&step_id),
                            &err_msg,
                            json!({}),
                        );
                        emit_mission_updated(&rt_watch, &failed, Some(prev), &err_msg);
                        prune_mission_coordination_state(
                            &rt_watch,
                            &mission_id,
                            failed.swarm_id.as_deref(),
                        );
                    }
                }
            }
            RunStatus::Canceled => {
                // Respect `paused_budget` if watchdog already paused the mission,
                // and never clobber an already-terminal step (e.g. finalized by `complete_mission`).
                if !step_already_terminal {
                    let target_step = if current_mission.status == MissionStatus::PausedBudget {
                        MissionStepStatus::PausedBudget
                    } else if current_mission.status == MissionStatus::Completed {
                        MissionStepStatus::Completed
                    } else {
                        MissionStepStatus::Canceled
                    };
                    if let Ok(Some(st)) = rt_watch.db.update_mission_step(
                        &step_id,
                        Some(target_step),
                        None,
                        final_delta,
                        final_run.error.as_deref(),
                        None,
                    ) {
                        emit_mission_step_updated(&rt_watch, &mission_id, &st, &corr_id);
                    }
                } else if final_delta > 0 {
                    if let Ok(Some(st)) = rt_watch.db.update_mission_step(
                        &step_id,
                        None,
                        None,
                        final_delta,
                        None,
                        None,
                    ) {
                        emit_mission_step_updated(&rt_watch, &mission_id, &st, &corr_id);
                    }
                }
                let _ = rt_watch.db.recompute_mission_usage(&mission_id);
                if current_mission.status.is_active() {
                    stop_mission_budget_watchdog(&rt_watch, &mission_id);
                    let note = final_run
                        .error
                        .unwrap_or_else(|| "Mission run canceled.".to_string());
                    if let Ok((prev, canceled)) = rt_watch.db.transition_mission_status(
                        &mission_id,
                        MissionStatus::Canceled,
                        Some(Some(&note)),
                        None,
                        None,
                        Some(&note),
                    ) {
                        let _ = rt_watch.db.append_mission_event(
                            &mission_id,
                            "canceled",
                            "system",
                            Some(prev),
                            Some(MissionStatus::Canceled),
                            Some(&run_id),
                            Some(&step_id),
                            &note,
                            json!({}),
                        );
                        emit_mission_updated(&rt_watch, &canceled, Some(prev), &note);
                        prune_mission_coordination_state(
                            &rt_watch,
                            &mission_id,
                            canceled.swarm_id.as_deref(),
                        );
                    }
                }
            }
            RunStatus::Interrupted => {
                if !step_already_terminal {
                    if let Ok(Some(st)) = rt_watch.db.update_mission_step(
                        &step_id,
                        Some(MissionStepStatus::Interrupted),
                        None,
                        final_delta,
                        Some("Interrupted"),
                        None,
                    ) {
                        emit_mission_step_updated(&rt_watch, &mission_id, &st, &corr_id);
                    }
                } else if final_delta > 0 {
                    if let Ok(Some(st)) = rt_watch.db.update_mission_step(
                        &step_id,
                        None,
                        None,
                        final_delta,
                        None,
                        None,
                    ) {
                        emit_mission_step_updated(&rt_watch, &mission_id, &st, &corr_id);
                    }
                }
                let _ = rt_watch.db.recompute_mission_usage(&mission_id);
            }
            _ => {}
        }
    });

    Ok(updated_step)
}

async fn launch_swarm_mission(
    rt: &Arc<AgentRuntime>,
    mission: &MissionRecord,
    initial_workers: Vec<AddSwarmWorkerRequest>,
    is_resume: bool,
    resume_instruction: Option<&str>,
    retry_interrupted_steps: bool,
) -> Result<()> {
    let swarm_id = match mission.swarm_id.clone() {
        Some(sid) => sid,
        None => {
            // Defensive: create and link a swarm if missing
            let swarm = rt.db.create_swarm(
                &mission.title,
                &mission.goal,
                mission.coordinator_thread_id.as_deref(),
                mission.working_directory.as_deref(),
            )?;
            let _ = rt.db.update_mission_fields(
                &mission.id,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(&swarm.id),
            )?;
            swarm.id
        }
    };

    if is_resume {
        let _ = rt.db.update_swarm_status(&swarm_id, "active");
        if retry_interrupted_steps {
            if let Ok(workers) = rt.db.list_swarm_workers(&swarm_id) {
                for w in workers {
                    if w.status == "stopped" || w.status == "error" {
                        let _ = rt.db.update_swarm_worker_state(
                            &w.id,
                            Some("waiting"),
                            Some(None),
                            None,
                            None,
                        );
                    }
                }
            }
            if let Ok(steps) = rt.db.list_mission_steps(&mission.id) {
                for s in steps {
                    if matches!(
                        s.status,
                        MissionStepStatus::Interrupted | MissionStepStatus::PausedBudget
                    ) {
                        let _ = rt.db.update_mission_step(
                            &s.id,
                            Some(MissionStepStatus::Pending),
                            None,
                            0,
                            None,
                            None,
                        );
                    }
                }
            }
        }
        let msg = match resume_instruction.map(str::trim).filter(|s| !s.is_empty()) {
            Some(instr) => format!("@coordinator [resumed] Mission resumed: {instr}"),
            None => "@coordinator [resumed] Mission resumed. Review roster state and continue remaining work without duplicating completed slices.".to_string(),
        };
        let _ = mission_swarm::post_board_message(rt, &swarm_id, "user", &msg, "user_steer").await;
        return Ok(());
    }

    // Fresh swarm mission launch: add any initial workers (honoring EffectiveCapabilitySpec + worker cap)
    let had_initial_workers = !initial_workers.is_empty();
    for worker_req in initial_workers {
        if let Err(err) = mission_swarm::add_worker(rt, &swarm_id, worker_req).await {
            warn!(mission_id = %mission.id, swarm_id = %swarm_id, %err, "Failed adding initial swarm worker");
        }
    }

    // If no initial workers were specified, launch coordinator planning turn linked to this mission
    if !had_initial_workers {
        if let (Some(swarm), Some(coord_tid)) = (
            rt.db.get_swarm(&swarm_id)?,
            mission.coordinator_thread_id.as_deref(),
        ) {
            if let (Ok(agent), Ok(Some(thread))) = (
                rt.get_agent(&mission.owner_agent_id)
                    .or_else(|_| rt.get_agent("jarvis")),
                rt.db.get_thread(coord_tid),
            ) {
                let prompt = mission_swarm::build_coordinator_prompt(rt, &swarm);
                let corr = CorrelationContext {
                    correlation_id: mission.correlation_id.clone(),
                    hop_count: 0,
                    causation_event_id: None,
                };
                if let Err(err) = launch_swarm_coordinator_turn(
                    rt,
                    &mission.id,
                    &swarm_id,
                    agent,
                    thread,
                    prompt,
                    Vec::new(),
                    false,
                    "swarm_coordinator".to_string(),
                    corr,
                    true,
                ) {
                    warn!(
                        mission_id = %mission.id,
                        swarm_id = %swarm_id,
                        %err,
                        "Failed to launch swarm coordinator Plan step"
                    );
                }
            }
        }
    }

    Ok(())
}

/// Transitions a newly created `Queued` swarm mission to `Running` and starts its Stage 2
/// `MissionBudgetWatchdog` and parent-brief observer without auto-spawning a coordinator turn.
pub(crate) async fn activate_linked_swarm_mission(
    rt: &Arc<AgentRuntime>,
    mission_id: &str,
) -> Result<MissionRecord> {
    check_preflight_budget(rt, mission_id).await?;
    let (prev, running) = rt.db.transition_mission_status(
        mission_id,
        MissionStatus::Running,
        Some(None),
        Some(None),
        None,
        None,
    )?;
    let _ = rt.db.append_mission_event(
        &running.id,
        "started",
        "user",
        Some(prev),
        Some(MissionStatus::Running),
        None,
        None,
        "Swarm mission started",
        json!({}),
    );
    emit_mission_updated(rt, &running, Some(prev), "Swarm mission started");
    spawn_mission_budget_watchdog(Arc::clone(rt), running.id.clone());
    spawn_parent_brief_observer(Arc::clone(rt), running.id.clone());
    Ok(running)
}

/// Creates a tracked `Plan` mission step, spawns the coordinator run bound to `mission_id`,
/// and launches a completion watcher so the `Plan` step transitions to `Completed`/`Failed`
/// (and fails the parent Mission if planning fails with 0 workers spawned).
#[allow(clippy::too_many_arguments)]
pub(crate) fn launch_swarm_coordinator_turn(
    rt: &Arc<AgentRuntime>,
    mission_id: &str,
    swarm_id: &str,
    agent: AgentDefinition,
    thread: ThreadRecord,
    prompt: String,
    attachments: Vec<HarnessAttachment>,
    dry_run: bool,
    trigger_source: String,
    correlation: CorrelationContext,
    append_user_message: bool,
) -> Result<RunRecord> {
    let mission = rt
        .db
        .get_mission(mission_id)?
        .ok_or_else(|| anyhow!("mission `{mission_id}` not found"))?;
    let existing_steps = rt.db.list_mission_steps(mission_id).unwrap_or_default();
    let next_index = existing_steps
        .iter()
        .map(|s| s.step_index)
        .max()
        .unwrap_or(0)
        + 1;

    let step = rt.db.create_mission_step(NewMissionStepParams {
        mission_id: mission.id.clone(),
        step_index: next_index,
        step_kind: MissionStepKind::Plan,
        title: format!("Coordinate swarm: {}", mission.title),
        agent_id: agent.meta.id.clone(),
        archetype: agent.meta.archetype,
        roster_name: Some("coordinator".to_string()),
        status: MissionStepStatus::Running,
        thread_id: Some(thread.id.clone()),
        run_id: None,
        swarm_worker_id: None,
        model: mission.model.clone(),
    })?;

    match spawn_mission_run_with_attachments(
        rt,
        agent,
        thread,
        &mission.id,
        Some(&step.id),
        prompt,
        attachments,
        dry_run,
        trigger_source,
        correlation,
        append_user_message,
    ) {
        Ok(run) => {
            let updated_step = rt
                .db
                .update_mission_step(
                    &step.id,
                    Some(MissionStepStatus::Running),
                    Some(&run.id),
                    0,
                    None,
                    None,
                )?
                .unwrap_or(step);
            emit_mission_step_updated(rt, &mission.id, &updated_step, &mission.correlation_id);
            spawn_swarm_plan_step_watcher(
                Arc::clone(rt),
                mission.id.clone(),
                swarm_id.to_string(),
                updated_step.id,
                run.id.clone(),
                mission.correlation_id,
            );
            Ok(run)
        }
        Err(err) => {
            let err_msg = format!("Failed to launch coordinator planning run: {err}");
            if let Ok(Some(st)) = rt.db.update_mission_step(
                &step.id,
                Some(MissionStepStatus::Failed),
                None,
                0,
                None,
                Some(&err_msg),
            ) {
                emit_mission_step_updated(rt, &mission.id, &st, &mission.correlation_id);
            }
            Err(err)
        }
    }
}

fn spawn_swarm_plan_step_watcher(
    rt_watch: Arc<AgentRuntime>,
    mission_id: String,
    swarm_id: String,
    step_id: String,
    run_id: String,
    corr_id: String,
) {
    tokio::spawn(async move {
        let mut bus_rx = rt_watch.bus.subscribe();
        let mut interval = tokio::time::interval(Duration::from_millis(500));
        let mut last_step_status = MissionStepStatus::Running;
        let mut recorded_tool_calls: u32 = 0;

        let final_run = loop {
            if let Ok(Some(r)) = rt_watch.db.get_run(&run_id) {
                let observed_calls = u32::try_from(r.steps_taken).unwrap_or(u32::MAX);
                let delta = observed_calls.saturating_sub(recorded_tool_calls);
                match r.status {
                    RunStatus::Completed
                    | RunStatus::Failed
                    | RunStatus::Canceled
                    | RunStatus::Interrupted => break r,
                    RunStatus::WaitingApproval
                        if last_step_status != MissionStepStatus::WaitingApproval =>
                    {
                        last_step_status = MissionStepStatus::WaitingApproval;
                        if let Ok(Some(st)) = rt_watch.db.update_mission_step(
                            &step_id,
                            Some(MissionStepStatus::WaitingApproval),
                            None,
                            delta,
                            Some("Waiting for approval"),
                            None,
                        ) {
                            recorded_tool_calls = recorded_tool_calls.saturating_add(delta);
                            emit_mission_step_updated(&rt_watch, &mission_id, &st, &corr_id);
                        }
                    }
                    RunStatus::WaitingInput
                        if last_step_status != MissionStepStatus::WaitingInput =>
                    {
                        last_step_status = MissionStepStatus::WaitingInput;
                        if let Ok(Some(st)) = rt_watch.db.update_mission_step(
                            &step_id,
                            Some(MissionStepStatus::WaitingInput),
                            None,
                            delta,
                            Some("Waiting for user input"),
                            None,
                        ) {
                            recorded_tool_calls = recorded_tool_calls.saturating_add(delta);
                            emit_mission_step_updated(&rt_watch, &mission_id, &st, &corr_id);
                        }
                    }
                    RunStatus::Running
                        if last_step_status != MissionStepStatus::Running || delta > 0 =>
                    {
                        last_step_status = MissionStepStatus::Running;
                        if let Ok(Some(st)) = rt_watch.db.update_mission_step(
                            &step_id,
                            Some(MissionStepStatus::Running),
                            None,
                            delta,
                            None,
                            None,
                        ) {
                            recorded_tool_calls = recorded_tool_calls.saturating_add(delta);
                            emit_mission_step_updated(&rt_watch, &mission_id, &st, &corr_id);
                        }
                    }
                    _ => {}
                }
            } else {
                return;
            }

            tokio::select! {
                ev = bus_rx.recv() => {
                    if let Ok(event) = ev {
                        if event.run_id.as_deref() == Some(run_id.as_str())
                            && matches!(
                                event.kind,
                                EventKind::AgentRunCompleted
                                    | EventKind::AgentRunFailed
                                    | EventKind::AgentRunCanceled
                                    | EventKind::ApprovalRequested
                                    | EventKind::ApprovalDecided
                                    | EventKind::ClarificationRequested
                                    | EventKind::ClarificationAnswered
                            )
                        {
                            continue;
                        }
                    }
                }
                _ = interval.tick() => {}
            }
        };

        let Some(current_mission) = rt_watch.db.get_mission(&mission_id).ok().flatten() else {
            return;
        };
        let existing_step = rt_watch.db.get_mission_step(&step_id).ok().flatten();
        let step_already_terminal = existing_step.as_ref().is_some_and(|s| {
            matches!(
                s.status,
                MissionStepStatus::Completed
                    | MissionStepStatus::Failed
                    | MissionStepStatus::Canceled
            )
        });
        let already_counted = existing_step
            .as_ref()
            .map(|s| s.tool_calls_count)
            .unwrap_or(recorded_tool_calls)
            .max(recorded_tool_calls);
        let final_calls = u32::try_from(final_run.steps_taken).unwrap_or(u32::MAX);
        let final_delta = final_calls.saturating_sub(already_counted);

        match final_run.status {
            RunStatus::Completed => {
                if !step_already_terminal {
                    if let Ok(Some(st)) = rt_watch.db.update_mission_step(
                        &step_id,
                        Some(MissionStepStatus::Completed),
                        None,
                        final_delta,
                        Some("Coordinator planning turn completed."),
                        None,
                    ) {
                        emit_mission_step_updated(&rt_watch, &mission_id, &st, &corr_id);
                    }
                } else if final_delta > 0 {
                    if let Ok(Some(st)) = rt_watch.db.update_mission_step(
                        &step_id,
                        None,
                        None,
                        final_delta,
                        None,
                        None,
                    ) {
                        emit_mission_step_updated(&rt_watch, &mission_id, &st, &corr_id);
                    }
                }
                let _ = rt_watch.db.recompute_mission_usage(&mission_id);
            }
            RunStatus::Failed => {
                let err_msg = final_run
                    .error
                    .clone()
                    .unwrap_or_else(|| "Coordinator planning run failed.".to_string());
                if !step_already_terminal {
                    if let Ok(Some(st)) = rt_watch.db.update_mission_step(
                        &step_id,
                        Some(MissionStepStatus::Failed),
                        None,
                        final_delta,
                        None,
                        Some(&err_msg),
                    ) {
                        emit_mission_step_updated(&rt_watch, &mission_id, &st, &corr_id);
                    }
                } else if final_delta > 0 {
                    if let Ok(Some(st)) = rt_watch.db.update_mission_step(
                        &step_id,
                        None,
                        None,
                        final_delta,
                        None,
                        None,
                    ) {
                        emit_mission_step_updated(&rt_watch, &mission_id, &st, &corr_id);
                    }
                }
                let _ = rt_watch.db.recompute_mission_usage(&mission_id);
                let worker_count = rt_watch
                    .db
                    .list_swarm_workers(&swarm_id)
                    .map(|w| w.len())
                    .unwrap_or(0);
                if worker_count == 0 && current_mission.status.is_active() {
                    let _ = fail_mission(
                        &rt_watch,
                        &mission_id,
                        FailMissionRequest {
                            reason: Some(err_msg),
                        },
                    )
                    .await;
                }
            }
            RunStatus::Canceled => {
                if !step_already_terminal {
                    let target_step = if current_mission.status == MissionStatus::PausedBudget {
                        MissionStepStatus::PausedBudget
                    } else if current_mission.status == MissionStatus::Completed {
                        MissionStepStatus::Completed
                    } else {
                        MissionStepStatus::Canceled
                    };
                    if let Ok(Some(st)) = rt_watch.db.update_mission_step(
                        &step_id,
                        Some(target_step),
                        None,
                        final_delta,
                        final_run.error.as_deref(),
                        None,
                    ) {
                        emit_mission_step_updated(&rt_watch, &mission_id, &st, &corr_id);
                    }
                } else if final_delta > 0 {
                    if let Ok(Some(st)) = rt_watch.db.update_mission_step(
                        &step_id,
                        None,
                        None,
                        final_delta,
                        None,
                        None,
                    ) {
                        emit_mission_step_updated(&rt_watch, &mission_id, &st, &corr_id);
                    }
                }
                let _ = rt_watch.db.recompute_mission_usage(&mission_id);
            }
            RunStatus::Interrupted => {
                if !step_already_terminal {
                    if let Ok(Some(st)) = rt_watch.db.update_mission_step(
                        &step_id,
                        Some(MissionStepStatus::Interrupted),
                        None,
                        final_delta,
                        Some("Interrupted"),
                        None,
                    ) {
                        emit_mission_step_updated(&rt_watch, &mission_id, &st, &corr_id);
                    }
                } else if final_delta > 0 {
                    if let Ok(Some(st)) = rt_watch.db.update_mission_step(
                        &step_id,
                        None,
                        None,
                        final_delta,
                        None,
                        None,
                    ) {
                        emit_mission_step_updated(&rt_watch, &mission_id, &st, &corr_id);
                    }
                }
                let _ = rt_watch.db.recompute_mission_usage(&mission_id);
            }
            _ => {}
        }
    });
}

/// Ensures any active run linked to `step` is marked `Canceled` in SQLite (preserving its
/// `steps_taken`) and computes the remaining `tool_calls_delta` to record on `step`.
fn finalize_step_run_and_delta(
    rt: &AgentRuntime,
    step: &MissionStepRecord,
    canceled_runs: &[(String, Option<String>)],
    cancel_note: &str,
) -> u32 {
    let Some(ref rid) = step.run_id else {
        return 0;
    };
    let Ok(Some(run)) = rt.db.get_run(rid) else {
        return 0;
    };
    let is_active_run = !matches!(
        run.status,
        RunStatus::Completed
            | RunStatus::Failed
            | RunStatus::Canceled
            | RunStatus::Interrupted
    );
    if is_active_run {
        rt.clear_pending_for_run(rid);
        let _ = rt.db.update_run(
            rid,
            RunStatus::Canceled,
            run.steps_taken,
            Some(cancel_note.to_string()),
        );
    }
    let run_calls = u32::try_from(run.steps_taken).unwrap_or(u32::MAX);
    if step.step_kind == MissionStepKind::Worker
        && (is_active_run || canceled_runs.iter().any(|(crid, _)| crid == rid))
    {
        run_calls
    } else {
        run_calls.saturating_sub(step.tool_calls_count)
    }
}

pub async fn cancel_mission(
    rt: &Arc<AgentRuntime>,
    mission_id: &str,
    req: CancelMissionRequest,
) -> Result<MissionRecord> {
    let note = req
        .reason
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Canceled by user.".to_string());

    stop_mission_budget_watchdog(rt, mission_id);

    let canceled_runs = rt.cancel_mission_runs(mission_id, CancelReason::UserCanceled(note.clone()));
    for (run_id, sid) in &canceled_runs {
        rt.clear_pending_for_run(run_id);
        if let Some(session_id) = sid {
            let _ = tokio::time::timeout(
                Duration::from_secs(10),
                rt.harness.cancel_session(session_id, None),
            )
            .await;
        }
        if let Ok(Some(run)) = rt.db.get_run(run_id) {
            if !matches!(
                run.status,
                RunStatus::Completed
                    | RunStatus::Failed
                    | RunStatus::Canceled
                    | RunStatus::Interrupted
            ) {
                let _ = rt.db.update_run(
                    run_id,
                    RunStatus::Canceled,
                    run.steps_taken,
                    Some(note.clone()),
                );
            }
        }
    }

    let (prev, updated) = rt.db.transition_mission_status(
        mission_id,
        MissionStatus::Canceled,
        Some(Some(&note)),
        None,
        None,
        Some(&note),
    )?;

    // Cancel any non-terminal mission steps
    if let Ok(steps) = rt.db.list_mission_steps(mission_id) {
        for step in steps {
            if !matches!(
                step.status,
                MissionStepStatus::Completed
                    | MissionStepStatus::Failed
                    | MissionStepStatus::Canceled
            ) {
                let delta = finalize_step_run_and_delta(rt, &step, &canceled_runs, &note);
                let _ = rt.db.update_mission_step(
                    &step.id,
                    Some(MissionStepStatus::Canceled),
                    None,
                    delta,
                    Some(&note),
                    None,
                );
            }
        }
    }

    if let Some(ref sid) = updated.swarm_id {
        let _ = mission_swarm::stop_swarm(rt, sid, Some(&note), Some("paused")).await;
    }

    let _ = rt.db.append_mission_event(
        mission_id,
        "canceled",
        "user",
        Some(prev),
        Some(MissionStatus::Canceled),
        None,
        None,
        &note,
        json!({ "canceled_runs": canceled_runs.len() }),
    );
    emit_mission_updated(rt, &updated, Some(prev), &note);
    prune_mission_coordination_state(rt, mission_id, updated.swarm_id.as_deref());
    info!(mission_id = %mission_id, canceled_runs = canceled_runs.len(), "Mission canceled");
    Ok(updated)
}

pub async fn fail_mission(
    rt: &Arc<AgentRuntime>,
    mission_id: &str,
    req: FailMissionRequest,
) -> Result<MissionRecord> {
    let reason = req
        .reason
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Marked failed by user.".to_string());

    stop_mission_budget_watchdog(rt, mission_id);

    let canceled_runs =
        rt.cancel_mission_runs(mission_id, CancelReason::UserCanceled(reason.clone()));
    for (run_id, sid) in &canceled_runs {
        rt.clear_pending_for_run(run_id);
        if let Some(session_id) = sid {
            let _ = tokio::time::timeout(
                Duration::from_secs(10),
                rt.harness.cancel_session(session_id, None),
            )
            .await;
        }
        if let Ok(Some(run)) = rt.db.get_run(run_id) {
            if !matches!(
                run.status,
                RunStatus::Completed
                    | RunStatus::Failed
                    | RunStatus::Canceled
                    | RunStatus::Interrupted
            ) {
                let _ = rt.db.update_run(
                    run_id,
                    RunStatus::Canceled,
                    run.steps_taken,
                    Some(reason.clone()),
                );
            }
        }
    }

    let (prev, updated) = rt.db.transition_mission_status(
        mission_id,
        MissionStatus::Failed,
        Some(Some(&reason)),
        None,
        None,
        Some(&reason),
    )?;

    if let Ok(steps) = rt.db.list_mission_steps(mission_id) {
        for step in steps {
            if !matches!(
                step.status,
                MissionStepStatus::Completed
                    | MissionStepStatus::Failed
                    | MissionStepStatus::Canceled
            ) {
                let delta = finalize_step_run_and_delta(rt, &step, &canceled_runs, &reason);
                let _ = rt.db.update_mission_step(
                    &step.id,
                    Some(MissionStepStatus::Failed),
                    None,
                    delta,
                    None,
                    Some(&reason),
                );
            }
        }
    }

    if let Some(ref sid) = updated.swarm_id {
        let already_failed = rt
            .db
            .get_swarm(sid)
            .ok()
            .flatten()
            .is_some_and(|s| s.status == "failed");
        if !already_failed {
            let _ = mission_swarm::stop_swarm(rt, sid, Some(&reason), Some("failed")).await;
        }
    }

    let _ = rt.db.append_mission_event(
        mission_id,
        "status_changed",
        "user",
        Some(prev),
        Some(MissionStatus::Failed),
        None,
        None,
        &reason,
        json!({}),
    );
    emit_mission_updated(rt, &updated, Some(prev), &reason);
    prune_mission_coordination_state(rt, mission_id, updated.swarm_id.as_deref());
    Ok(updated)
}

pub async fn complete_mission(
    rt: &Arc<AgentRuntime>,
    mission_id: &str,
    req: CompleteMissionRequest,
) -> Result<MissionRecord> {
    let current = rt
        .db
        .get_mission(mission_id)?
        .ok_or_else(|| anyhow!("mission `{mission_id}` not found"))?;
    if matches!(
        current.status,
        MissionStatus::PausedBudget | MissionStatus::Interrupted
    ) && !req.accept_partial
    {
        return Err(anyhow!(
            "completing a `{}` mission requires `accept_partial: true`",
            current.status.as_str()
        ));
    }
    if !current.status.can_transition_to(MissionStatus::Completed) {
        return Err(anyhow!(
            "invalid mission status transition: `{}` -> `{}` for mission `{mission_id}`",
            current.status.as_str(),
            MissionStatus::Completed.as_str()
        ));
    }

    stop_mission_budget_watchdog(rt, mission_id);

    let summary = req
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Mission completed.");

    // Cancel any active mission runs (single-mode turns, coordinator turns, or workers)
    // before finalizing steps and marking the mission completed.
    let cancel_note = format!("Mission completed: {summary}");
    let canceled_runs =
        rt.cancel_mission_runs(mission_id, CancelReason::UserCanceled(cancel_note.clone()));
    for (run_id, sid) in &canceled_runs {
        rt.clear_pending_for_run(run_id);
        if let Some(session_id) = sid {
            let _ = tokio::time::timeout(
                Duration::from_secs(10),
                rt.harness.cancel_session(session_id, None),
            )
            .await;
        }
        if let Ok(Some(run)) = rt.db.get_run(run_id) {
            if !matches!(
                run.status,
                RunStatus::Completed
                    | RunStatus::Failed
                    | RunStatus::Canceled
                    | RunStatus::Interrupted
            ) {
                let _ = rt.db.update_run(
                    run_id,
                    RunStatus::Canceled,
                    run.steps_taken,
                    Some(cancel_note.clone()),
                );
            }
        }
    }

    // Finalize all non-terminal mission steps before transitioning the mission to Completed.
    if let Ok(steps) = rt.db.list_mission_steps(mission_id) {
        for step in steps {
            if !matches!(
                step.status,
                MissionStepStatus::Completed
                    | MissionStepStatus::Failed
                    | MissionStepStatus::Canceled
            ) {
                let delta = finalize_step_run_and_delta(rt, &step, &canceled_runs, &cancel_note);
                if let Ok(Some(st)) = rt.db.update_mission_step(
                    &step.id,
                    Some(MissionStepStatus::Completed),
                    None,
                    delta,
                    Some(summary),
                    None,
                ) {
                    emit_mission_step_updated(rt, mission_id, &st, &current.correlation_id);
                }
            }
        }
    }

    let _ = rt.db.recompute_mission_usage(mission_id);

    let (prev, updated) = rt.db.transition_mission_status(
        mission_id,
        MissionStatus::Completed,
        Some(None),
        None,
        Some(summary),
        None,
    )?;

    if let Some(ref sid) = updated.swarm_id {
        let already_completed = rt
            .db
            .get_swarm(sid)
            .ok()
            .flatten()
            .is_some_and(|s| s.status == "completed");
        if !already_completed {
            let _ = mission_swarm::update_swarm_status(rt, sid, "completed").await;
        }
    }

    let _ = rt.db.append_mission_event(
        mission_id,
        "status_changed",
        "user",
        Some(prev),
        Some(MissionStatus::Completed),
        None,
        None,
        summary,
        json!({
            "accept_partial": req.accept_partial,
            "canceled_runs": canceled_runs.len(),
        }),
    );
    emit_mission_updated(rt, &updated, Some(prev), summary);
    prune_mission_coordination_state(rt, mission_id, updated.swarm_id.as_deref());
    Ok(updated)
}

pub async fn delete_mission(rt: &Arc<AgentRuntime>, mission_id: &str, force: bool) -> Result<bool> {
    let Some(existing) = rt.db.get_mission(mission_id)? else {
        return Ok(false);
    };
    if existing.status.is_active() {
        if !force {
            return Err(anyhow!(
                "cannot delete active mission `{mission_id}` without `force=true`"
            ));
        }
        let _ = cancel_mission(
            rt,
            mission_id,
            CancelMissionRequest {
                reason: Some("Canceled prior to deletion.".to_string()),
            },
        )
        .await;
    } else {
        stop_mission_budget_watchdog(rt, mission_id);
    }
    let deleted = rt.db.delete_mission(mission_id)?;
    if deleted {
        prune_mission_coordination_state(rt, mission_id, existing.swarm_id.as_deref());
        if let Some(ref sid) = existing.swarm_id {
            if let Err(err) = Box::pin(mission_swarm::delete_swarm(rt, sid)).await {
                warn!(
                    mission_id = %mission_id,
                    swarm_id = %sid,
                    %err,
                    "Failed to clean up backing swarm during mission deletion"
                );
            }
        }
    }
    Ok(deleted)
}

fn build_single_resume_prompt(
    rt: &AgentRuntime,
    mission: &MissionRecord,
    instruction: Option<&str>,
) -> String {
    let steps = rt.db.list_mission_steps(&mission.id).unwrap_or_default();
    let completed_steps: Vec<String> = steps
        .iter()
        .filter(|s| s.status == MissionStepStatus::Completed)
        .map(|s| {
            format!(
                "- Step {}: {} ({})",
                s.step_index,
                s.title,
                s.summary.as_deref().unwrap_or("done")
            )
        })
        .collect();
    let deliverables = rt
        .db
        .list_mission_deliverables(&crate::db::missions::DeliverableListFilter {
            mission_id: Some(mission.id.clone()),
            ..Default::default()
        })
        .unwrap_or_default();
    let del_lines: Vec<String> = deliverables
        .iter()
        .map(|d| format!("- [{}] {}", d.kind.as_str(), d.title))
        .collect();

    let mut prompt = format!(
        "[Mission Resumed — `{}` (id: `{}`)]\nGoal: {}\n",
        mission.title, mission.id, mission.goal
    );
    if !completed_steps.is_empty() {
        prompt.push_str("\n## Already Completed Steps\n");
        prompt.push_str(&completed_steps.join("\n"));
        prompt.push('\n');
    }
    if !del_lines.is_empty() {
        prompt.push_str("\n## Existing Deliverables\n");
        prompt.push_str(&del_lines.join("\n"));
        prompt.push('\n');
    }
    if let Some(instr) = instruction.map(str::trim).filter(|s| !s.is_empty()) {
        prompt.push_str("\n## User Resume Instruction\n");
        prompt.push_str(instr);
        prompt.push('\n');
    }
    prompt.push_str("\nContinue from where execution paused without duplicating completed work.");
    prompt
}

fn truncate_chars(raw: &str, max: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max).collect();
    out.push('…');
    out
}

pub(crate) fn resolve_parent_thread_id(mission: &MissionRecord) -> Option<String> {
    for key in ["parent_thread_id", "promoted_from_thread", "thread_id"] {
        if let Some(tid) = mission
            .metadata
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(tid.to_string());
        }
    }
    if let Some(src) = mission
        .source_ref
        .as_deref()
        .map(str::trim)
        .and_then(|s| s.strip_prefix("thread:"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(src.to_string());
    }
    mission
        .coordinator_thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn is_internal_mission_or_worker_thread(rt: &AgentRuntime, thread: &ThreadRecord) -> bool {
    let title = thread.title.trim();
    if title.starts_with("[Swarm]")
        || title.starts_with("Swarm:")
        || title.starts_with("[Mission]")
        || title.starts_with("[Autopilot]")
    {
        return true;
    }

    let swarms = rt.db.list_swarms().unwrap_or_default();
    if swarms
        .iter()
        .any(|s| s.workers.iter().any(|w| w.thread_id == thread.id))
    {
        return true;
    }

    if thread.agent_mode == "autopilot" {
        let is_swarm_coord = swarms
            .iter()
            .any(|s| s.coordinator_thread_id.as_deref() == Some(thread.id.as_str()));
        if thread.mission_id.is_some() || is_swarm_coord {
            return true;
        }
    }

    false
}

fn collapse_single_line(raw: &str, max_chars: usize) -> String {
    let cleaned = raw
        .lines()
        .map(|line| {
            let trimmed = line.trim();
            let stripped = trimmed
                .trim_start_matches('#')
                .trim_start_matches(['-', '*', '>'])
                .trim();
            stripped
        })
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" — ");
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, max_chars)
}

fn format_parent_thread_mission_brief(
    rt: &AgentRuntime,
    mission: &MissionRecord,
    reason: &str,
) -> Option<String> {
    let title = collapse_single_line(&mission.title, 90);
    let clean_reason = collapse_single_line(reason, 220);

    match mission.status {
        MissionStatus::Completed => {
            let detail_src = mission
                .summary
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(reason);
            let detail = collapse_single_line(detail_src, 220);
            if detail.is_empty() {
                Some(format!("✅ **Mission completed:** {title}"))
            } else {
                Some(format!("✅ **Mission completed:** {title}\n{detail}"))
            }
        }
        MissionStatus::Failed => {
            let detail_src = mission
                .error
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(reason);
            let detail = collapse_single_line(detail_src, 220);
            if detail.is_empty() {
                Some(format!("❌ **Mission failed:** {title}"))
            } else {
                Some(format!("❌ **Mission failed:** {title}\n{detail}"))
            }
        }
        MissionStatus::PausedBudget => {
            let detail_src = mission
                .pause_reason
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(reason);
            let detail = collapse_single_line(detail_src, 220);
            if detail.is_empty() {
                Some(format!(
                    "⏸️ **Mission paused (budget limit):** {title}\nReview its budget in Missions to resume or accept partial results."
                ))
            } else {
                Some(format!(
                    "⏸️ **Mission paused (budget limit):** {title}\n{detail}"
                ))
            }
        }
        MissionStatus::WaitingInput => {
            let question = rt
                .db
                .list_clarifications_for_mission(&mission.id, true)
                .ok()
                .and_then(|list| list.into_iter().next())
                .map(|c| collapse_single_line(&c.question, 200))
                .filter(|s| !s.is_empty());
            let detail = question.unwrap_or_else(|| {
                if clean_reason.is_empty() {
                    "Respond to the pending question to continue.".to_string()
                } else {
                    clean_reason
                }
            });
            Some(format!("❓ **Mission needs your input:** {title}\n{detail}"))
        }
        MissionStatus::WaitingApproval => {
            let approval_detail = rt
                .db
                .list_approvals_for_mission(&mission.id, true)
                .ok()
                .and_then(|list| list.into_iter().next())
                .map(|a| {
                    collapse_single_line(
                        &format!("Pending approval for `{}`: {}", a.tool_name, a.reason),
                        200,
                    )
                })
                .filter(|s| !s.is_empty());
            let detail = approval_detail.unwrap_or_else(|| {
                if clean_reason.is_empty() {
                    "Approve or reject the pending action to continue.".to_string()
                } else {
                    clean_reason
                }
            });
            Some(format!(
                "🔐 **Mission waiting for approval:** {title}\n{detail}"
            ))
        }
        _ => None,
    }
}

/// Appends a concise 1–2 line assistant status brief into the mission's parent user chat thread
/// (skipping internal autopilot / swarm-worker threads and deduplicating identical state transitions).
pub(crate) fn maybe_post_parent_thread_brief(
    rt: &AgentRuntime,
    mission: &MissionRecord,
    from_status: Option<MissionStatus>,
    reason: &str,
) -> bool {
    if mission.status == MissionStatus::Running {
        if let Ok(mut map) = rt.mission_coord.last_briefed_status.lock() {
            map.remove(&mission.id);
        }
        return false;
    }

    if !matches!(
        mission.status,
        MissionStatus::Completed
            | MissionStatus::Failed
            | MissionStatus::PausedBudget
            | MissionStatus::WaitingInput
            | MissionStatus::WaitingApproval
    ) {
        return false;
    }

    if from_status == Some(mission.status) {
        return false;
    }

    let Some(parent_thread_id) = resolve_parent_thread_id(mission) else {
        return false;
    };

    let Ok(Some(parent_thread)) = rt.db.get_thread(&parent_thread_id) else {
        return false;
    };

    if is_internal_mission_or_worker_thread(rt, &parent_thread) {
        return false;
    }

    {
        let mut map = rt
            .mission_coord
            .last_briefed_status
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if map.get(&mission.id) == Some(&mission.status) {
            return false;
        }
        map.insert(mission.id.clone(), mission.status);
    }

    let Some(brief) = format_parent_thread_mission_brief(rt, mission, reason) else {
        return false;
    };

    // Guard against duplicate posts across restarts or rapid observer/status-change races.
    if let Ok(recent) = rt.db.list_messages(&parent_thread_id, 6) {
        let trimmed_brief = brief.trim();
        if recent
            .iter()
            .rev()
            .take(3)
            .any(|m| m.role == "assistant" && m.content.trim() == trimmed_brief)
        {
            return false;
        }
    }

    match rt.db.append_message_with_agent(
        &parent_thread_id,
        "assistant",
        &brief,
        Some("jarvis".to_string()),
        None,
        None,
        None,
    ) {
        Ok(msg) => {
            let _ = rt.bus.publish(
                BusEvent::new(
                    format!("thread.{parent_thread_id}.message"),
                    EventKind::MessagePosted,
                    Some("jarvis".to_string()),
                    Some(parent_thread_id),
                    None,
                    CorrelationContext {
                        correlation_id: mission.correlation_id.clone(),
                        hop_count: 0,
                        causation_event_id: None,
                    },
                    json!({
                        "message": msg,
                        "mission_status_brief": true,
                        "mission_id": mission.id,
                        "mission_status": mission.status.as_str(),
                    }),
                )
                .with_mission_id(Some(mission.id.clone())),
            );
            true
        }
        Err(err) => {
            warn!(
                mission_id = %mission.id,
                parent_thread_id = %parent_thread_id,
                %err,
                "Failed to append mission status brief to parent thread"
            );
            false
        }
    }
}

/// Lightweight per-mission EventBus observer that forwards `budget.rs` status transitions
/// (`paused_budget`, `waiting_approval`, `waiting_input`) to `maybe_post_parent_thread_brief`
/// until the mission reaches a terminal state.
fn spawn_parent_brief_observer(rt: Arc<AgentRuntime>, mission_id: String) {
    {
        let mut observers = rt
            .mission_coord
            .active_brief_observers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !observers.insert(mission_id.clone()) {
            return;
        }
    }

    let mut bus_rx = rt.bus.subscribe();
    tokio::spawn(async move {
        loop {
            match bus_rx.recv().await {
                Ok(ev)
                    if ev.kind == EventKind::MissionUpdated
                        && ev.mission_id.as_deref() == Some(mission_id.as_str()) =>
                {
                    let from_status = ev
                        .payload
                        .get("from_status")
                        .and_then(|v| v.as_str())
                        .map(MissionStatus::from_db);
                    let reason = ev
                        .payload
                        .get("reason")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let mission = rt
                        .db
                        .get_mission(&mission_id)
                        .ok()
                        .flatten()
                        .or_else(|| {
                            ev.payload
                                .get("mission")
                                .and_then(|v| serde_json::from_value::<MissionRecord>(v.clone()).ok())
                        });
                    if let Some(m) = mission {
                        maybe_post_parent_thread_brief(&rt, &m, from_status, reason);
                        if m.status.is_terminal() {
                            break;
                        }
                    } else {
                        break;
                    }
                }
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    if let Ok(Some(m)) = rt.db.get_mission(&mission_id) {
                        maybe_post_parent_thread_brief(&rt, &m, None, "");
                        if m.status.is_terminal() {
                            break;
                        }
                    } else {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
        rt.mission_coord.prune_mission(&mission_id);
    });
}

pub(crate) fn emit_mission_updated(
    rt: &AgentRuntime,
    mission: &MissionRecord,
    from_status: Option<MissionStatus>,
    reason: &str,
) {
    let _ = rt.bus.publish(
        BusEvent::new(
            format!("mission.{}.updated", mission.id),
            EventKind::MissionUpdated,
            Some(mission.owner_agent_id.clone()),
            mission.coordinator_thread_id.clone(),
            None,
            CorrelationContext {
                correlation_id: mission.correlation_id.clone(),
                hop_count: 0,
                causation_event_id: None,
            },
            json!({
                "mission": mission,
                "from_status": from_status,
                "to_status": mission.status,
                "reason": reason,
            }),
        )
        .with_mission_id(Some(mission.id.clone())),
    );
    maybe_post_parent_thread_brief(rt, mission, from_status, reason);
}

pub(crate) fn emit_mission_step_updated(
    rt: &AgentRuntime,
    mission_id: &str,
    step: &MissionStepRecord,
    correlation_id: &str,
) {
    let _ = rt.bus.publish(
        BusEvent::new(
            format!("mission.{mission_id}.step"),
            EventKind::MissionStepUpdated,
            Some(step.agent_id.clone()),
            step.thread_id.clone(),
            step.run_id.clone(),
            CorrelationContext {
                correlation_id: correlation_id.to_string(),
                hop_count: 0,
                causation_event_id: None,
            },
            json!({ "mission_id": mission_id, "step": step }),
        )
        .with_mission_id(Some(mission_id.to_string())),
    );
}
