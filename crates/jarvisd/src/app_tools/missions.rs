use super::{emit_ui_refresh, opt_bool, opt_str, opt_string_vec, opt_usize, spec};
use crate::db::missions::MissionListFilter;
use crate::harness::HarnessCustomToolSpec;
use crate::missions::MissionService;
use crate::state::{AgentRuntime, AppToolCallContext};
use anyhow::{anyhow, Result};
use jarvis_core::{
    AutonomyTier, CancelMissionRequest, CompleteMissionRequest, CreateMissionDeliverableRequest,
    CreateMissionRequest, DeliverableKind, DeliverableStatus, MissionBudget, MissionMode,
    MissionSource, MissionStatus, ResumeMissionRequest,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub(crate) fn specs() -> Vec<HarnessCustomToolSpec> {
    vec![
        spec(
            "jarvis_mission_create",
            "Create Mission",
            "Create a durable, budget-governed Jarvis Mission (`single` or `swarm` mode) backed by SQLite WAL and deterministic idempotency keys. Supports named `budget_profile` presets (`quick`, `standard`, `deep`, `custom`), explicit `budget` overrides, `autonomy_tier` (`observe`, `recommend`, `execute`), and `idempotency_key`. Requesting a budget above default limits or `autonomy_tier: execute` requires explicit user approval.",
            json!({
                "type": "object",
                "required": ["goal"],
                "properties": {
                    "title": { "type": "string", "description": "Optional short title (auto-derived from goal if omitted)." },
                    "goal": { "type": "string", "description": "Clear, verifiable goal statement for this Mission." },
                    "mode": {
                        "type": "string",
                        "enum": ["single", "swarm"],
                        "description": "Execution mode: 'single' (default) or 'swarm' (multi-worker)."
                    },
                    "owner_agent_id": { "type": "string", "description": "Owning specialist or orchestrator agent ID (defaults to current agent or 'jarvis')." },
                    "coordinator_thread_id": { "type": "string", "description": "Optional existing thread ID to link as coordinator thread." },
                    "working_directory": { "type": "string", "description": "Optional workspace path override." },
                    "model": { "type": "string", "description": "Optional model override." },
                    "priority": { "type": "string", "enum": ["low", "normal", "high", "urgent"] },
                    "autonomy_tier": {
                        "type": "string",
                        "enum": ["observe", "recommend", "execute"],
                        "description": "Execution autonomy tier (defaults to agent tier; 'execute' is approval-gated)."
                    },
                    "budget_profile": {
                        "type": "string",
                        "enum": ["quick", "standard", "deep", "custom"],
                        "description": "Named hard safety budget preset (default 'standard')."
                    },
                    "budget": {
                        "type": "object",
                        "description": "Optional explicit MissionBudget cap overrides (`max_tokens`, `max_tool_calls`, `max_wall_clock_secs`, `max_workers`, `max_ai_credits`, `max_premium_requests`, `warn_threshold_pct`)."
                    },
                    "idempotency_key": { "type": "string", "description": "Optional caller-supplied deduplication key." },
                    "source": {
                        "type": "string",
                        "enum": ["chat", "automation", "inbox", "task", "api", "manual"]
                    },
                    "source_ref": { "type": "string", "description": "Optional origin reference (e.g., task ID or PR URL)." },
                    "task_ids": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional native task IDs to link to this Mission."
                    },
                    "auto_start": { "type": "boolean", "description": "Whether to start immediately (default true; false creates as 'queued')." },
                    "metadata": { "type": "object", "description": "Optional structured metadata." }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_mission_get",
            "Get Mission Detail",
            "Inspect full details for a Mission: status, mode, budget vs. live usage, breach info, steps, runs, deliverables, recent lifecycle events, pending approvals/clarifications, linked tasks, and optional swarm detail.",
            json!({
                "type": "object",
                "required": ["mission_id"],
                "properties": {
                    "mission_id": { "type": "string", "description": "Target Mission ID." }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_mission_list",
            "List Missions",
            "List Jarvis Missions ordered active-first with optional filters (`status`, `mode`, `owner_agent_id`, `source`, `include_terminal`, `limit`), budget utilization, and pending gate counts.",
            json!({
                "type": "object",
                "properties": {
                    "status": {
                        "type": "string",
                        "enum": ["queued", "running", "waiting_approval", "waiting_input", "paused_budget", "interrupted", "completed", "failed", "canceled"]
                    },
                    "mode": { "type": "string", "enum": ["single", "swarm"] },
                    "owner_agent_id": { "type": "string" },
                    "source": { "type": "string", "enum": ["chat", "automation", "inbox", "task", "api", "manual"] },
                    "include_terminal": { "type": "boolean", "description": "Include completed/failed/canceled missions (default true)." },
                    "limit": { "type": "integer", "description": "Max missions to return (default 30, max 100)." }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_mission_resume",
            "Resume Mission",
            "Resume a `queued`, `interrupted`, or `paused_budget` Mission. Resuming a `paused_budget` Mission or supplying a `budget_override` that raises/clears any cap ALWAYS requires explicit user approval via PolicyEngine.",
            json!({
                "type": "object",
                "required": ["mission_id"],
                "properties": {
                    "mission_id": { "type": "string", "description": "Target Mission ID." },
                    "note": { "type": "string", "description": "Optional follow-up instruction or operator note for the resumed Mission." },
                    "instruction": { "type": "string", "description": "Alias for `note`." },
                    "budget_override": {
                        "type": "object",
                        "description": "Required when resuming from `paused_budget`; must strictly raise or clear the breached dimension(s)."
                    },
                    "retry_interrupted_steps": { "type": "boolean", "description": "Whether to retry interrupted steps/workers (default true)." }
                }
            }),
            false,
            false,
        ),
        spec(
            "jarvis_mission_cancel",
            "Cancel Mission",
            "Cancel an active, paused, or interrupted Mission (cancels all in-flight runs and pauses any linked swarm).",
            json!({
                "type": "object",
                "required": ["mission_id"],
                "properties": {
                    "mission_id": { "type": "string", "description": "Target Mission ID." },
                    "reason": { "type": "string", "description": "Optional reason for canceling the Mission." }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_mission_complete",
            "Complete Mission",
            "Mark a Mission as `completed` with a final synthesized `summary`. Pass `accept_partial: true` when explicitly closing a `paused_budget` or `interrupted` Mission with partial deliverables.",
            json!({
                "type": "object",
                "required": ["mission_id"],
                "properties": {
                    "mission_id": { "type": "string", "description": "Target Mission ID." },
                    "summary": { "type": "string", "description": "Concise final summary of outcomes and deliverables." },
                    "accept_partial": { "type": "boolean", "description": "Must be true to complete a `paused_budget` or `interrupted` Mission with partial results." }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_mission_record_deliverable",
            "Record Mission Deliverable",
            "Attach a first-class structured deliverable (`markdown_report`, `file_artifact`, `git_diff`, `wiki_page`, `pr_review`, `external_link`, `json_data`, `table_csv`) to a Mission so it appears directly on the Mission card and Deliverables gallery.",
            json!({
                "type": "object",
                "required": ["mission_id", "title"],
                "properties": {
                    "mission_id": { "type": "string", "description": "Target Mission ID." },
                    "title": { "type": "string", "description": "Human-readable deliverable title." },
                    "kind": {
                        "type": "string",
                        "enum": ["markdown_report", "file_artifact", "git_diff", "wiki_page", "pr_review", "external_link", "json_data", "table_csv"],
                        "description": "Deliverable kind (default 'markdown_report')."
                    },
                    "summary": { "type": "string", "description": "Short 1-2 line summary for cards." },
                    "content": { "type": "string", "description": "Inline Markdown, JSON, diff, or CSV content." },
                    "file_path": { "type": "string", "description": "Optional local file path for file artifacts." },
                    "uri": { "type": "string", "description": "Optional URL, PR link, or wiki URI." },
                    "mime_type": { "type": "string", "description": "Optional MIME type (e.g. 'text/markdown', 'application/json')." },
                    "step_id": { "type": "string", "description": "Optional Mission step ID that produced this deliverable." },
                    "status": {
                        "type": "string",
                        "enum": ["draft", "ready", "approved", "superseded", "archived"],
                        "description": "Deliverable status (default 'ready')."
                    },
                    "metadata": { "type": "object", "description": "Optional structured metadata." }
                }
            }),
            true,
            false,
        ),
    ]
}

fn resolve_budget_from_args(args: &Value) -> Result<Option<MissionBudget>> {
    let profile_preset = match opt_str(args, "budget_profile") {
        Some(name) => Some(MissionBudget::preset(name).ok_or_else(|| {
            anyhow!(
                "invalid `budget_profile` `{name}` (expected 'quick', 'standard', 'deep', or 'custom')"
            )
        })?),
        None => None,
    };

    let explicit_budget = match args.get("budget") {
        None | Some(Value::Null) => None,
        Some(val) => Some(
            serde_json::from_value::<MissionBudget>(val.clone())
                .map_err(|err| anyhow!("invalid `budget` object: {err}"))?,
        ),
    };

    match (profile_preset, explicit_budget) {
        (Some(preset), Some(overrides)) => Ok(Some(preset.merge_overrides(&overrides))),
        (Some(preset), None) => Ok(Some(preset)),
        (None, Some(mut explicit)) => {
            if let Some(ref p) = explicit.profile {
                if let Some(preset) = MissionBudget::preset(p) {
                    explicit = preset.merge_overrides(&explicit);
                }
            }
            Ok(Some(explicit))
        }
        (None, None) => Ok(None),
    }
}

pub(crate) async fn tool_mission_create(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let goal = opt_str(args, "goal")
        .ok_or_else(|| anyhow!("`goal` is required"))?
        .to_string();
    let title = opt_str(args, "title").map(str::to_string);
    let mode = opt_str(args, "mode")
        .map(MissionMode::from_db)
        .unwrap_or_default();
    let source = opt_str(args, "source")
        .map(MissionSource::from_db)
        .or(Some(MissionSource::Chat));
    let source_ref = opt_str(args, "source_ref").map(str::to_string);
    let idempotency_key = opt_str(args, "idempotency_key").map(str::to_string);
    let owner_agent_id = opt_str(args, "owner_agent_id")
        .map(str::to_string)
        .or_else(|| Some(ctx.agent_id.clone()));
    let coordinator_thread_id = opt_str(args, "coordinator_thread_id").map(str::to_string);
    let working_directory = opt_str(args, "working_directory").map(str::to_string);
    let model = opt_str(args, "model").map(str::to_string);
    let autonomy_tier = opt_str(args, "autonomy_tier").map(AutonomyTier::from_db);
    let priority = opt_str(args, "priority").map(str::to_string);
    let budget = resolve_budget_from_args(args)?;
    let task_ids = opt_string_vec(args, "task_ids").unwrap_or_default();
    let auto_start = opt_bool(args, "auto_start").unwrap_or(true);
    let metadata = args
        .get("metadata")
        .cloned()
        .filter(|v| !v.is_null())
        .unwrap_or_else(|| json!({}));

    let svc = MissionService::new(Arc::clone(rt));
    let resp = svc
        .create_mission(
            CreateMissionRequest {
                title,
                goal,
                mode,
                source,
                source_ref,
                idempotency_key: idempotency_key.clone(),
                owner_agent_id,
                coordinator_thread_id,
                working_directory,
                model,
                autonomy_tier,
                priority,
                budget,
                workers: Vec::new(),
                task_ids,
                auto_start,
                metadata,
            },
            idempotency_key.as_deref(),
        )
        .await?;

    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.mission_created",
        json!({
            "mission_id": resp.mission.id,
            "deduplicated": resp.deduplicated,
        }),
    );

    Ok(json!({
        "mission": resp.mission,
        "deduplicated": resp.deduplicated,
        "summary": if resp.deduplicated {
            format!("Deduplicated existing mission `{}` ({})", resp.mission.title, resp.mission.id)
        } else {
            format!(
                "Created {} mission `{}` ({}, status `{}`)",
                resp.mission.mode.as_str(),
                resp.mission.title,
                resp.mission.id,
                resp.mission.status.as_str()
            )
        },
    }))
}

pub(crate) fn tool_mission_get(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let mission_id = opt_str(args, "mission_id")
        .or_else(|| opt_str(args, "id"))
        .ok_or_else(|| anyhow!("`mission_id` is required"))?;
    let svc = MissionService::new(Arc::clone(rt));
    let detail = svc
        .get_mission_detail(mission_id)?
        .ok_or_else(|| anyhow!("mission `{mission_id}` not found"))?;

    Ok(json!({
        "mission": detail.mission,
        "steps": detail.steps,
        "runs": detail.runs,
        "deliverables": detail.deliverables,
        "events": detail.events,
        "swarm": detail.swarm,
        "pending_approvals": detail.pending_approvals,
        "pending_clarifications": detail.pending_clarifications,
        "linked_tasks": detail.linked_tasks,
        "summary": format!(
            "Mission `{}` ({}): {} step(s), {} deliverable(s), {} pending approval(s)",
            detail.mission.title,
            detail.mission.status.as_str(),
            detail.steps.len(),
            detail.deliverables.len(),
            detail.pending_approvals.len()
        ),
    }))
}

pub(crate) fn tool_mission_list(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let status = opt_str(args, "status").map(MissionStatus::from_db);
    let mode = opt_str(args, "mode").map(MissionMode::from_db);
    let owner_agent_id = opt_str(args, "owner_agent_id").map(str::to_string);
    let source = opt_str(args, "source").map(MissionSource::from_db);
    let include_terminal = opt_bool(args, "include_terminal").unwrap_or(true);
    let limit = opt_usize(args, "limit").unwrap_or(30).clamp(1, 100);

    let svc = MissionService::new(Arc::clone(rt));
    let missions = svc.list_missions(&MissionListFilter {
        status,
        mode,
        owner_agent_id,
        source,
        include_terminal,
        limit: Some(limit),
    })?;
    let active_count = missions.iter().filter(|m| m.status.is_active()).count();

    Ok(json!({
        "count": missions.len(),
        "active_count": active_count,
        "missions": missions,
        "summary": format!("{} mission(s) ({} active)", missions.len(), active_count),
    }))
}

pub(crate) async fn tool_mission_resume(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let mission_id = opt_str(args, "mission_id")
        .or_else(|| opt_str(args, "id"))
        .ok_or_else(|| anyhow!("`mission_id` is required"))?;
    let instruction = opt_str(args, "note")
        .or_else(|| opt_str(args, "instruction"))
        .map(str::to_string);
    let retry_interrupted_steps = opt_bool(args, "retry_interrupted_steps").unwrap_or(true);

    let budget_override = match args.get("budget_override") {
        None | Some(Value::Null) => None,
        Some(val) => {
            let mut parsed: MissionBudget = serde_json::from_value(val.clone())
                .map_err(|err| anyhow!("invalid `budget_override`: {err}"))?;
            if let Some(ref p) = parsed.profile {
                if let Some(preset) = MissionBudget::preset(p) {
                    parsed = preset.merge_overrides(&parsed);
                }
            }
            Some(parsed)
        }
    };

    let svc = MissionService::new(Arc::clone(rt));
    let updated = svc
        .resume_mission(
            mission_id,
            ResumeMissionRequest {
                instruction,
                budget_override,
                retry_interrupted_steps,
            },
        )
        .await?;

    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.mission_updated",
        json!({ "mission_id": updated.id, "status": updated.status.as_str() }),
    );

    Ok(json!({
        "resumed": true,
        "mission": updated,
        "summary": format!("Resumed mission `{}` ({})", updated.title, updated.status.as_str()),
    }))
}

pub(crate) async fn tool_mission_cancel(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let mission_id = opt_str(args, "mission_id")
        .or_else(|| opt_str(args, "id"))
        .ok_or_else(|| anyhow!("`mission_id` is required"))?;
    let reason = opt_str(args, "reason").map(str::to_string);

    let svc = MissionService::new(Arc::clone(rt));
    let updated = svc
        .cancel_mission(mission_id, CancelMissionRequest { reason })
        .await?;

    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.mission_updated",
        json!({ "mission_id": updated.id, "status": updated.status.as_str() }),
    );

    Ok(json!({
        "canceled": true,
        "mission": updated,
        "summary": format!("Canceled mission `{}` ({})", updated.title, updated.id),
    }))
}

pub(crate) async fn tool_mission_complete(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let mission_id = opt_str(args, "mission_id")
        .or_else(|| opt_str(args, "id"))
        .ok_or_else(|| anyhow!("`mission_id` is required"))?;
    let summary = opt_str(args, "summary").map(str::to_string);
    let accept_partial = opt_bool(args, "accept_partial").unwrap_or(false);

    let svc = MissionService::new(Arc::clone(rt));
    let updated = svc
        .complete_mission(
            mission_id,
            CompleteMissionRequest {
                summary,
                accept_partial,
            },
        )
        .await?;

    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.mission_updated",
        json!({ "mission_id": updated.id, "status": updated.status.as_str() }),
    );

    Ok(json!({
        "completed": true,
        "mission": updated,
        "summary": format!("Completed mission `{}` ({})", updated.title, updated.id),
    }))
}

pub(crate) fn tool_mission_record_deliverable(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let mission_id = opt_str(args, "mission_id")
        .or_else(|| opt_str(args, "id"))
        .or(ctx.mission_id.as_deref())
        .ok_or_else(|| anyhow!("`mission_id` is required"))?;
    let title = opt_str(args, "title")
        .ok_or_else(|| anyhow!("`title` is required"))?
        .to_string();
    let kind = opt_str(args, "kind")
        .map(DeliverableKind::from_db)
        .unwrap_or(DeliverableKind::MarkdownReport);
    let status = opt_str(args, "status").map(DeliverableStatus::from_db);
    let metadata = args
        .get("metadata")
        .cloned()
        .filter(|v| !v.is_null())
        .unwrap_or_else(|| json!({}));

    let svc = MissionService::new(Arc::clone(rt));
    let deliverable = svc.record_deliverable(
        mission_id,
        CreateMissionDeliverableRequest {
            step_id: opt_str(args, "step_id").map(str::to_string),
            run_id: Some(ctx.run_id.clone()),
            thread_id: Some(ctx.thread_id.clone()),
            agent_id: Some(ctx.agent_id.clone()),
            kind,
            title,
            summary: opt_str(args, "summary").map(str::to_string),
            content: args
                .get("content")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            file_path: opt_str(args, "file_path").map(str::to_string),
            uri: opt_str(args, "uri").map(str::to_string),
            mime_type: opt_str(args, "mime_type").map(str::to_string),
            status,
            metadata,
        },
    )?;

    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.mission_deliverable_created",
        json!({
            "mission_id": mission_id,
            "deliverable_id": deliverable.id,
        }),
    );

    Ok(json!({
        "deliverable": deliverable,
        "summary": format!(
            "Recorded {} deliverable `{}` on mission `{}`",
            deliverable.kind.as_str(),
            deliverable.title,
            mission_id
        ),
    }))
}
