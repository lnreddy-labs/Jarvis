use super::{opt_bool, opt_str, spec};
use crate::db::{parse_task_timestamp, TaskQueryFilter};
use crate::harness::HarnessCustomToolSpec;
use crate::state::{AgentRuntime, AppToolCallContext};
use anyhow::{anyhow, Result};
use jarvis_core::{
    BusEvent, CreateTaskItem, CreateTasksRequest, EventKind, UpdateTaskRequest,
};
use serde_json::{json, Value};

pub(crate) fn specs() -> Vec<HarnessCustomToolSpec> {
    vec![
        spec(
            "jarvis_create_tasks",
            "Create Tasks",
            "Create one or more personal tasks/to-dos with optional due dates, smart reminders, priority, project, mission_id, and tags. Accepts either `{ tasks: [...] }` for bulk capture or a single top-level `{ title, ... }` object. ALWAYS use this instead of creating AGENT.md automations for personal tasks and reminders.",
            json!({
                "type": "object",
                "properties": {
                    "tasks": {
                        "type": "array",
                        "description": "List of tasks to create in bulk.",
                        "items": {
                            "type": "object",
                            "required": ["title"],
                            "properties": {
                                "title": { "type": "string", "description": "Short, actionable task title." },
                                "notes": { "type": "string", "description": "Optional details or context." },
                                "priority": { "type": "string", "enum": ["urgent", "high", "medium", "low"] },
                                "due_at": { "type": "string", "description": "Optional due timestamp (RFC-3339 with local offset or YYYY-MM-DD)." },
                                "remind_at": { "type": "string", "description": "Optional explicit reminder timestamp (RFC-3339 with local offset or YYYY-MM-DD). Defaults to due_at if omitted." },
                                "project": { "type": "string", "description": "Optional project/area name." },
                                "mission_id": { "type": "string", "description": "Optional linked Mission ID." },
                                "tags": { "type": "array", "items": { "type": "string" } },
                                "notify_teams": { "type": "boolean", "description": "Whether to also send a Microsoft Teams reminder when due (default true)." }
                            }
                        }
                    },
                    "title": { "type": "string", "description": "Single-task shorthand: task title." },
                    "notes": { "type": "string" },
                    "priority": { "type": "string", "enum": ["urgent", "high", "medium", "low"] },
                    "due_at": { "type": "string" },
                    "remind_at": { "type": "string" },
                    "project": { "type": "string" },
                    "mission_id": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "notify_teams": { "type": "boolean" }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_list_tasks",
            "List Tasks",
            "Query and filter native Jarvis tasks (open, overdue, due today, no due date, by priority/project/tag/search) and return accurate summary counts.",
            json!({
                "type": "object",
                "properties": {
                    "status": {
                        "type": "string",
                        "description": "Filter by status: 'open' (default: todo, in_progress, waiting), 'all', 'todo', 'in_progress', 'waiting', 'done', or 'canceled'."
                    },
                    "overdue_only": { "type": "boolean", "description": "If true, only return open tasks whose due_at is in the past." },
                    "due_before": { "type": "string", "description": "Return tasks due on or before this timestamp (RFC-3339 or YYYY-MM-DD)." },
                    "due_after": { "type": "string", "description": "Return tasks due on or after this timestamp (RFC-3339 or YYYY-MM-DD)." },
                    "no_due_date": { "type": "boolean", "description": "If true, only return tasks with no due_at." },
                    "priority": { "type": "string", "enum": ["urgent", "high", "medium", "low"] },
                    "project": { "type": "string" },
                    "tag": { "type": "string" },
                    "search": { "type": "string", "description": "Case-insensitive substring search across title, notes, project, and tags." },
                    "limit": { "type": "integer", "description": "Maximum number of tasks to return (default 50)." }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_update_task",
            "Update Task",
            "Update, complete, reopen, reschedule, snooze, or link/unlink a mission on an existing task by its ID or title.",
            json!({
                "type": "object",
                "required": ["id_or_title"],
                "properties": {
                    "id_or_title": { "type": "string", "description": "Exact task ID, exact title, or unique open title substring." },
                    "title": { "type": "string" },
                    "notes": { "type": "string" },
                    "status": { "type": "string", "enum": ["todo", "in_progress", "waiting", "done", "canceled"] },
                    "priority": { "type": "string", "enum": ["urgent", "high", "medium", "low"] },
                    "due_at": { "type": "string", "description": "New due timestamp (RFC-3339 or YYYY-MM-DD), or empty string '' to clear." },
                    "remind_at": { "type": "string", "description": "New reminder timestamp (RFC-3339 or YYYY-MM-DD), or empty string '' to clear." },
                    "snooze_minutes": { "type": "integer", "description": "Snooze reminder by N minutes from now (resets reminded_at)." },
                    "project": { "type": "string", "description": "New project name, or empty string '' to clear." },
                    "mission_id": { "type": "string", "description": "Optional Mission ID to link, or empty string '' to unlink." },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "notify_teams": { "type": "boolean" }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_delete_task",
            "Delete Task",
            "Permanently delete a task by its ID or title.",
            json!({
                "type": "object",
                "required": ["id_or_title"],
                "properties": {
                    "id_or_title": { "type": "string", "description": "Exact task ID, exact title, or unique open title substring." }
                }
            }),
            true,
            false,
        ),
    ]
}

fn emit_task_updated(rt: &AgentRuntime, ctx: &AppToolCallContext, action: &str, payload: Value) {
    let _ = rt.bus.publish(BusEvent::new(
        format!("task.{action}"),
        EventKind::TaskUpdated,
        Some(ctx.agent_id.clone()),
        Some(ctx.thread_id.clone()),
        Some(ctx.run_id.clone()),
        ctx.correlation.clone(),
        payload,
    ));
}

pub(crate) fn tool_create_tasks(
    rt: &AgentRuntime,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let req: CreateTasksRequest = serde_json::from_value(args.clone()).map_err(|err| {
        anyhow!(
            "invalid arguments for jarvis_create_tasks (expected `tasks: [...]` or `title`): {err}"
        )
    })?;
    let mut items: Vec<CreateTaskItem> = req.into_items();
    if items.is_empty() {
        return Err(anyhow!("at least one task item is required"));
    }

    let mut created = Vec::with_capacity(items.len());
    for item in &mut items {
        if item
            .source_thread_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
        {
            item.source_thread_id = Some(ctx.thread_id.clone());
        }
        let record = rt.db.create_task(item)?;
        created.push(record);
    }

    emit_task_updated(
        rt,
        ctx,
        "created",
        json!({ "action": "created", "count": created.len(), "tasks": &created }),
    );

    Ok(json!({
        "count": created.len(),
        "created": created,
    }))
}

pub(crate) fn tool_list_tasks(rt: &AgentRuntime, args: &Value) -> Result<Value> {
    let due_before = match opt_str(args, "due_before") {
        Some(s) => Some(parse_task_timestamp(s)?),
        None => None,
    };
    let due_after = match opt_str(args, "due_after") {
        Some(s) => Some(parse_task_timestamp(s)?),
        None => None,
    };
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .map(|n| (n as usize).clamp(1, 200))
        .or(Some(50));

    let filter = TaskQueryFilter {
        status: opt_str(args, "status").map(str::to_string),
        overdue_only: opt_bool(args, "overdue_only").unwrap_or(false),
        due_before,
        due_after,
        no_due_date: opt_bool(args, "no_due_date").unwrap_or(false),
        priority: opt_str(args, "priority").map(str::to_string),
        project: opt_str(args, "project").map(str::to_string),
        tag: opt_str(args, "tag").map(str::to_string),
        search: opt_str(args, "search").map(str::to_string),
        limit,
    };

    let (tasks, summary) = rt.db.list_tasks(&filter)?;
    Ok(json!({
        "summary": summary,
        "tasks": tasks,
    }))
}

pub(crate) fn tool_update_task(
    rt: &AgentRuntime,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let id_or_title =
        opt_str(args, "id_or_title").ok_or_else(|| anyhow!("`id_or_title` is required"))?;
    let found = rt
        .db
        .find_task_by_id_or_title(id_or_title)?
        .ok_or_else(|| anyhow!("no matching task found for `{id_or_title}`"))?;

    let patch: UpdateTaskRequest = serde_json::from_value(args.clone())
        .map_err(|err| anyhow!("invalid update fields for jarvis_update_task: {err}"))?;
    let updated = rt
        .db
        .update_task(&found.id, &patch)?
        .ok_or_else(|| anyhow!("task `{}` no longer exists", found.id))?;

    emit_task_updated(
        rt,
        ctx,
        "updated",
        json!({ "action": "updated", "task": &updated }),
    );

    Ok(json!({
        "task": updated,
    }))
}

pub(crate) fn tool_delete_task(
    rt: &AgentRuntime,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let id_or_title =
        opt_str(args, "id_or_title").ok_or_else(|| anyhow!("`id_or_title` is required"))?;
    let found = rt
        .db
        .find_task_by_id_or_title(id_or_title)?
        .ok_or_else(|| anyhow!("no matching task found for `{id_or_title}`"))?;

    let deleted = rt.db.delete_task(&found.id)?;
    if deleted {
        emit_task_updated(
            rt,
            ctx,
            "deleted",
            json!({ "action": "deleted", "id": found.id, "title": found.title }),
        );
    }

    Ok(json!({
        "deleted": deleted,
        "id": found.id,
        "title": found.title,
    }))
}
