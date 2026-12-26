use super::default_true_bool;
use crate::db::{parse_task_timestamp, TaskQueryFilter};
use crate::state::AgentRuntime;
use crate::scheduler::event_topic_matches;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use jarvis_core::{
    ApprovalDecisionRequest, BusEvent, CorrelationContext, CreateTasksRequest, EventKind,
    EventRecipesResponse, RunRecord, RunStatus, TestEventRequest, TestEventResponse,
    TodayAutomationRunItem, TodayBriefingDigest, TodayBriefingResponse, TodayUpcomingItem,
    TodayWikiPulseItem, TriggerSpec, UpdateTaskRequest, WebhookRecipeItem,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Deserialize)]
pub(super) struct ApprovalQuery {
    #[serde(default)]
    pending_only: bool,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct EventsQuery {
    #[serde(default)]
    after_seq: Option<i64>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub(super) struct AnswerClarificationRequest {
    #[serde(default)]
    answer: Option<String>,
    #[serde(default)]
    remember: bool,
    #[serde(default)]
    dismissed: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct SubagentsQuery {
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default = "default_subagent_limit")]
    limit: usize,
}

fn default_subagent_limit() -> usize {
    120
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ReplayRunRequest {
    #[serde(default = "default_true_bool")]
    dry_run: bool,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct CancelRunRequest {
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct UsageSummaryQuery {
    #[serde(default)]
    range: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct UsageQuotaQuery {
    #[serde(default)]
    refresh: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct TasksQuery {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    overdue_only: bool,
    #[serde(default)]
    no_due_date: bool,
    #[serde(default)]
    due_before: Option<String>,
    #[serde(default)]
    due_after: Option<String>,
    #[serde(default)]
    priority: Option<String>,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    tag: Option<String>,
    #[serde(default)]
    search: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Serialize)]
struct CorrelationTrace {
    correlation_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    mission_id: Option<String>,
    title: String,
    agent_id: String,
    agent_name: String,
    status: String,
    has_runs: bool,
    dry_run: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<jarvis_core::UsageSummary>,
    started_at: String,
    max_hop: u8,
    run_count: usize,
    runs: Vec<RunRecord>,
    events: Vec<BusEvent>,
}

// ---------------------------------------------------------------------------
// Approvals & Clarifications
// ---------------------------------------------------------------------------

pub(super) async fn list_approvals(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<ApprovalQuery>,
) -> impl IntoResponse {
    match rt.db.list_approvals(q.pending_only) {
        Ok(items) => (StatusCode::OK, Json(json!(items))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn decide_approval(
    State(rt): State<Arc<AgentRuntime>>,
    Path(approval_id): Path<String>,
    Json(req): Json<ApprovalDecisionRequest>,
) -> impl IntoResponse {
    match rt.resolve_approval_decision(&approval_id, &req).await {
        Ok(record) => (StatusCode::OK, Json(json!(record))).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

fn clarification_to_json(
    item: &jarvis_core::ClarificationRecord,
    recommended_index: Option<usize>,
) -> serde_json::Value {
    let mut val = serde_json::to_value(item).unwrap_or_else(|_| json!({}));
    if let (Some(idx), Some(obj)) = (recommended_index, val.as_object_mut()) {
        obj.insert("recommended_index".to_string(), json!(idx));
    }
    val
}

pub(super) async fn list_clarifications(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<ApprovalQuery>,
) -> impl IntoResponse {
    match rt.db.list_clarifications(q.pending_only) {
        Ok(items) => {
            let rec_indices = rt
                .db
                .list_clarification_recommended_indices()
                .unwrap_or_default();
            let enriched: Vec<serde_json::Value> = items
                .iter()
                .map(|c| clarification_to_json(c, rec_indices.get(&c.id).copied()))
                .collect();
            (StatusCode::OK, Json(json!(enriched))).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn answer_clarification(
    State(rt): State<Arc<AgentRuntime>>,
    Path(clarification_id): Path<String>,
    Json(req): Json<AnswerClarificationRequest>,
) -> impl IntoResponse {
    match rt
        .resolve_clarification(&clarification_id, req.answer, req.remember, req.dismissed)
        .await
    {
        Ok((clarification, memory_key)) => {
            let rec_idx = rt
                .db
                .get_clarification_recommended_index(&clarification.id)
                .ok()
                .flatten();
            (
                StatusCode::OK,
                Json(json!({
                    "clarification": clarification_to_json(&clarification, rec_idx),
                    "memory_key": memory_key,
                    "resumed_run": serde_json::Value::Null,
                })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

// ---------------------------------------------------------------------------
// Today Command Center & Tasks
// ---------------------------------------------------------------------------

const TODAY_BRIEFING_AGENT_ID: &str = "daily-briefing";
const TODAY_BRIEFING_TRIGGER: &str = "today_briefing";

fn clip_preview(s: &str, max_chars: usize) -> String {
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let mut out: String = collapsed.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn trigger_schedule_label(triggers: &[TriggerSpec]) -> String {
    let parts: Vec<String> = triggers
        .iter()
        .filter_map(|t| match t {
            TriggerSpec::Cron { expression } => Some(format!("cron {}", expression.trim())),
            TriggerSpec::Interval { every_secs } => {
                let secs = *every_secs;
                Some(if secs >= 3600 && secs % 3600 == 0 {
                    format!("every {}h", secs / 3600)
                } else if secs >= 60 && secs % 60 == 0 {
                    format!("every {}m", secs / 60)
                } else {
                    format!("every {secs}s")
                })
            }
            TriggerSpec::Event { topic } => Some(format!("on {topic}")),
            TriggerSpec::WatchFolder { path, .. } => {
                let trimmed = path.trim();
                let folder = std::path::Path::new(trimmed)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(trimmed);
                Some(format!("watch · {folder}"))
            }
            TriggerSpec::Once { run_at } => {
                let formatted = chrono::DateTime::parse_from_rfc3339(run_at.trim())
                    .map(|dt| {
                        dt.with_timezone(&chrono::Local)
                            .format("%b %d, %H:%M")
                            .to_string()
                    })
                    .unwrap_or_else(|_| run_at.trim().to_string());
                Some(format!("once · {formatted}"))
            }
            TriggerSpec::Manual => None,
        })
        .collect();
    if parts.is_empty() {
        "manual".to_string()
    } else {
        parts.join(", ")
    }
}

fn run_is_today_briefing(run: &RunRecord) -> bool {
    run.agent_id == TODAY_BRIEFING_AGENT_ID || run.trigger_source == TODAY_BRIEFING_TRIGGER
}

fn build_today_briefing(rt: &AgentRuntime) -> TodayBriefingResponse {
    let now = chrono::Utc::now();

    let pending_approvals = rt.db.list_approvals(true).unwrap_or_default();
    let pending_clarifications = rt.db.list_clarifications(true).unwrap_or_default();

    let agent_names: HashMap<String, String> = rt
        .agents
        .read()
        .map(|g| {
            g.values()
                .map(|a| (a.meta.id.clone(), a.meta.name.clone()))
                .collect()
        })
        .unwrap_or_default();
    let name_for = |agent_id: &str| -> String {
        agent_names.get(agent_id).cloned().unwrap_or_else(|| {
            if agent_id == "jarvis" {
                "Jarvis".to_string()
            } else {
                agent_id.to_string()
            }
        })
    };

    let all_runs = rt.db.list_runs(500).unwrap_or_default();
    let cutoff_48h = now - chrono::Duration::hours(48);
    let recent_runs: Vec<TodayAutomationRunItem> = all_runs
        .iter()
        .filter(|r| r.started_at >= cutoff_48h)
        .filter(|r| r.agent_id != "jarvis" || r.status == RunStatus::Failed)
        .take(12)
        .map(|r| {
            let raw_summary = if r.status == RunStatus::Failed {
                r.error.clone().unwrap_or_else(|| "Run failed.".to_string())
            } else {
                rt.latest_assistant_message_since(&r.thread_id, Some(r.started_at))
                    .map(|m| m.content)
                    .or_else(|| r.error.clone())
                    .unwrap_or_default()
            };
            TodayAutomationRunItem {
                run_id: r.id.clone(),
                agent_id: r.agent_id.clone(),
                agent_name: name_for(&r.agent_id),
                thread_id: r.thread_id.clone(),
                status: r.status.as_str().to_string(),
                summary: clip_preview(&raw_summary, 240),
                started_at: r.started_at,
                finished_at: r.finished_at,
            }
        })
        .collect();

    let mut upcoming_automations: Vec<TodayUpcomingItem> = rt
        .list_automations()
        .into_iter()
        .filter(|a| a.enabled && !a.archived && a.next_run_at.is_some())
        .map(|a| TodayUpcomingItem {
            schedule_label: trigger_schedule_label(&a.triggers),
            agent_id: a.id,
            agent_name: a.name,
            description: a.description,
            next_run_at: a.next_run_at,
        })
        .collect();
    upcoming_automations.sort_by_key(|u| u.next_run_at);
    upcoming_automations.truncate(8);

    let cutoff_24h = now - chrono::Duration::hours(24);
    let active_swarms: Vec<jarvis_core::SwarmRecord> = rt
        .db
        .list_swarms()
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.status == "active" || s.updated_at >= cutoff_24h)
        .take(6)
        .collect();

    let overview = rt.kb.overview().ok();
    let recent_wiki_pages: Vec<TodayWikiPulseItem> = overview
        .as_ref()
        .map(|ov| {
            ov.wiki_pages
                .iter()
                .take(6)
                .map(|p| TodayWikiPulseItem {
                    path: p.path.clone(),
                    title: p.title.clone(),
                    category: p.category.clone(),
                    summary: p.summary.clone(),
                    updated_at: p.updated_at.clone(),
                })
                .collect()
        })
        .unwrap_or_default();
    let uncompiled_raw_count = rt
        .kb
        .lint()
        .map(|r| r.uncompiled_raw_sources.len())
        .unwrap_or(0);

    let mut latest_briefing = all_runs
        .iter()
        .filter(|r| run_is_today_briefing(r) && r.status == RunStatus::Completed)
        .find_map(|r| {
            rt.latest_assistant_message_since(&r.thread_id, Some(r.started_at))
                .map(|m| TodayBriefingDigest {
                    available: true,
                    thread_id: Some(r.thread_id.clone()),
                    run_id: Some(r.id.clone()),
                    generated_at: r.finished_at.or(Some(m.created_at)),
                    content: Some(m.content),
                })
        })
        .unwrap_or_default();

    if !latest_briefing.available {
        if let Some(raw) = overview.as_ref().and_then(|ov| {
            ov.raw_sources
                .iter()
                .find(|r| r.path.contains(TODAY_BRIEFING_AGENT_ID))
        }) {
            if let Ok(detail) = rt.kb.read_page(&raw.path) {
                latest_briefing = TodayBriefingDigest {
                    available: true,
                    thread_id: None,
                    run_id: None,
                    generated_at: chrono::DateTime::parse_from_rfc3339(&detail.updated_at)
                        .ok()
                        .map(|d| d.with_timezone(&chrono::Utc)),
                    content: Some(detail.content),
                };
            }
        }
    }

    let (pending_tasks, task_summary) = rt
        .db
        .list_tasks(&TaskQueryFilter {
            limit: Some(8),
            ..Default::default()
        })
        .unwrap_or_default();

    let active_missions = rt.db.list_active_missions(20).unwrap_or_default();
    let recent_deliverables = rt.db.list_recent_deliverables(10).unwrap_or_default();

    TodayBriefingResponse {
        generated_at: now,
        pending_approvals,
        pending_clarifications,
        recent_runs,
        upcoming_automations,
        active_swarms,
        active_missions,
        recent_deliverables,
        recent_wiki_pages,
        uncompiled_raw_count,
        latest_briefing,
        pending_tasks,
        task_summary,
    }
}

pub(super) async fn get_today_briefing(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    let snapshot = build_today_briefing(&rt);
    (StatusCode::OK, Json(json!(snapshot))).into_response()
}

pub(super) async fn generate_today_briefing(
    State(rt): State<Arc<AgentRuntime>>,
) -> impl IntoResponse {
    let has_briefing_agent = rt.get_agent(TODAY_BRIEFING_AGENT_ID).is_ok();
    let (agent_id, prompt) = if has_briefing_agent {
        (TODAY_BRIEFING_AGENT_ID, None)
    } else {
        let root_dir = rt.kb.root_dir_display();
        (
            "jarvis",
            Some(format!(
                "Prepare my concise morning briefing for today.\n\
                 1. Read `{root_dir}/index.md` and skim the most relevant/recent pages in my Personal Knowledge Base (`{root_dir}/wiki/`, recent `{root_dir}/raw/` notes).\n\
                 2. Use `jarvis_list_tasks` to summarize overdue and due-today tasks (plus top-priority open items).\n\
                 3. Use `jarvis_review_traces` / `jarvis_list_threads` (if available) to review automation runs from the last 24–48h, highlighting failures.\n\
                 4. Use `jarvis_list_pending_gates` to surface pending approvals or questions waiting on me.\n\
                 Reply in Markdown with sections: **Top Priorities**, **Tasks & Deadlines**, **Automation Activity**, **Needs Your Attention**, **From Your Knowledge Base**. Keep it under 300 words."
            )),
        )
    };

    match rt
        .trigger_agent_with_fresh_thread(
            agent_id,
            prompt,
            None,
            Some(true),
            TODAY_BRIEFING_TRIGGER,
            CorrelationContext::root(),
            false,
            Vec::new(),
        )
        .await
    {
        Ok(run) => {
            let stamp = chrono::Local::now().format("%b %d");
            let _ = rt
                .db
                .update_thread_title_preserve_time(&run.thread_id, &format!("Today Briefing · {stamp}"));
            let thread_id = run.thread_id.clone();
            (
                StatusCode::OK,
                Json(json!({ "run": run, "thread_id": thread_id })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn list_tasks(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<TasksQuery>,
) -> impl IntoResponse {
    let due_before = match q.due_before.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => match parse_task_timestamp(raw) {
            Ok(dt) => Some(dt),
            Err(err) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": format!("invalid due_before: {err}") })),
                )
                    .into_response()
            }
        },
        None => None,
    };
    let due_after = match q.due_after.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => match parse_task_timestamp(raw) {
            Ok(dt) => Some(dt),
            Err(err) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": format!("invalid due_after: {err}") })),
                )
                    .into_response()
            }
        },
        None => None,
    };

    let filter = TaskQueryFilter {
        status: q.status,
        overdue_only: q.overdue_only,
        due_before,
        due_after,
        no_due_date: q.no_due_date,
        priority: q.priority,
        project: q.project,
        tag: q.tag,
        search: q.search,
        limit: q.limit.map(|l| l.clamp(1, 500)),
    };

    match rt.db.list_tasks(&filter) {
        Ok((tasks, summary)) => (
            StatusCode::OK,
            Json(json!({ "summary": summary, "tasks": tasks })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn create_tasks(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<CreateTasksRequest>,
) -> impl IntoResponse {
    let items = req.into_items();
    if items.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "at least one task item is required" })),
        )
            .into_response();
    }

    let mut created = Vec::with_capacity(items.len());
    for item in &items {
        match rt.db.create_task(item) {
            Ok(record) => created.push(record),
            Err(err) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": err.to_string() })),
                )
                    .into_response()
            }
        }
    }

    let _ = rt.bus.publish(BusEvent::new(
        "task.created",
        EventKind::TaskUpdated,
        None,
        None,
        None,
        CorrelationContext::root(),
        json!({ "action": "created", "count": created.len(), "tasks": &created }),
    ));

    (StatusCode::OK, Json(json!({ "created": created }))).into_response()
}

pub(super) async fn update_task(
    State(rt): State<Arc<AgentRuntime>>,
    Path(id): Path<String>,
    Json(patch): Json<UpdateTaskRequest>,
) -> impl IntoResponse {
    match rt.db.update_task(&id, &patch) {
        Ok(Some(updated)) => {
            let _ = rt.bus.publish(BusEvent::new(
                format!("task.{}.updated", updated.id),
                EventKind::TaskUpdated,
                None,
                updated.source_thread_id.clone(),
                None,
                CorrelationContext::root(),
                json!({ "action": "updated", "task": &updated }),
            ));
            (StatusCode::OK, Json(json!(updated))).into_response()
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("task `{id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn delete_task(
    State(rt): State<Arc<AgentRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match rt.db.delete_task(&id) {
        Ok(true) => {
            let _ = rt.bus.publish(BusEvent::new(
                format!("task.{id}.deleted"),
                EventKind::TaskUpdated,
                None,
                None,
                None,
                CorrelationContext::root(),
                json!({ "action": "deleted", "id": id }),
            ));
            (StatusCode::OK, Json(json!({ "deleted": true, "id": id }))).into_response()
        }
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("task `{id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

// ---------------------------------------------------------------------------
// Workflow Traces, Runs, Subagents, Usage, Metrics, Events
// ---------------------------------------------------------------------------

fn derive_event_trace_title(events: &[BusEvent], agent_name: &str) -> String {
    let Some(first) = events.first() else {
        return format!("{agent_name} · Event");
    };
    let has_run_events = events.iter().any(|e| {
        matches!(
            e.kind,
            EventKind::AgentRunStarted
                | EventKind::AgentRunCompleted
                | EventKind::AgentRunFailed
                | EventKind::AgentRunCanceled
        )
    });
    if has_run_events {
        return format!("{agent_name} · Archived thread run");
    }
    match first.kind {
        EventKind::ApprovalDecided => {
            let tool = first
                .payload
                .get("tool_name")
                .and_then(|v| v.as_str())
                .unwrap_or("tool");
            let approved = first.payload.get("approved").and_then(|v| v.as_bool());
            let verdict = match approved {
                Some(true) => "Approved",
                Some(false) => "Rejected",
                None => "Approval decided",
            };
            format!("{agent_name} · {verdict} `{tool}`")
        }
        EventKind::ApprovalRequested => format!("{agent_name} · Approval requested"),
        EventKind::ClarificationRequested => format!("{agent_name} · Clarification requested"),
        EventKind::ClarificationAnswered => format!("{agent_name} · Clarification answered"),
        EventKind::InboxEventReceived => format!("{agent_name} · Inbox ({})", first.topic),
        _ => format!("{agent_name} · {}", first.topic),
    }
}

fn derive_trace_status(runs: &[RunRecord], events: &[BusEvent]) -> String {
    if !runs.is_empty() {
        if runs.iter().any(|r| r.status == RunStatus::Failed) {
            return "failed".to_string();
        }
        if runs.iter().any(|r| r.status == RunStatus::Running) {
            return "running".to_string();
        }
        if runs.iter().any(|r| r.status == RunStatus::WaitingApproval) {
            return "waiting_approval".to_string();
        }
        if runs.iter().any(|r| r.status == RunStatus::WaitingInput) {
            return "waiting_input".to_string();
        }
        if runs.iter().any(|r| r.status == RunStatus::WaitingAuth) {
            return "waiting_auth".to_string();
        }
        if runs.iter().any(|r| r.status == RunStatus::Interrupted) {
            return "interrupted".to_string();
        }
        if runs.iter().any(|r| r.status == RunStatus::Canceled) {
            return "canceled".to_string();
        }
        return "completed".to_string();
    }
    if events.iter().any(|e| matches!(e.kind, EventKind::AgentRunFailed)) {
        return "failed".to_string();
    }
    if events.iter().any(|e| matches!(e.kind, EventKind::AgentRunCanceled)) {
        return "canceled".to_string();
    }
    if events.iter().any(|e| {
        matches!(e.kind, EventKind::ApprovalDecided)
            && e.payload.get("approved").and_then(|v| v.as_bool()) == Some(false)
    }) {
        return "canceled".to_string();
    }
    "completed".to_string()
}

fn build_correlation_trace(
    correlation_id: String,
    mut c_runs: Vec<RunRecord>,
    mut c_events: Vec<BusEvent>,
    thread_titles: &HashMap<String, String>,
    agent_names: &HashMap<String, String>,
) -> CorrelationTrace {
    c_runs.sort_by_key(|r| r.started_at);
    c_events.sort_by_key(|e| (e.seq.unwrap_or(i64::MAX), e.created_at));

    let max_hop = c_runs
        .iter()
        .map(|r| r.hop_count)
        .chain(c_events.iter().map(|e| e.correlation.hop_count))
        .max()
        .unwrap_or(0);

    let started_dt = c_runs
        .first()
        .map(|r| r.started_at)
        .into_iter()
        .chain(c_events.first().map(|e| e.created_at))
        .min();
    let started_at = started_dt.map(|dt| dt.to_rfc3339()).unwrap_or_default();

    let duration_ms = if !c_runs.is_empty() {
        let start = c_runs.iter().map(|r| r.started_at).min();
        let end = c_runs.iter().filter_map(|r| r.finished_at).max();
        match (start, end) {
            (Some(s), Some(e)) => Some((e - s).num_milliseconds().max(0) as u64),
            _ => None,
        }
    } else {
        None
    };

    let agent_id = c_runs
        .first()
        .map(|r| r.agent_id.clone())
        .or_else(|| c_events.iter().find_map(|e| e.agent_id.clone()))
        .unwrap_or_else(|| "system".to_string());
    let agent_name = agent_names
        .get(&agent_id)
        .cloned()
        .unwrap_or_else(|| agent_id.clone());

    let mission_id = c_runs
        .iter()
        .find_map(|r| r.mission_id.clone())
        .or_else(|| c_events.iter().find_map(|e| e.mission_id.clone()));

    let thread_id = c_runs.first().map(|r| r.thread_id.clone()).or_else(|| {
        c_events
            .iter()
            .find_map(|e| e.thread_id.clone())
            .filter(|tid| thread_titles.contains_key(tid))
    });

    let title = if let Some(ref tid) = thread_id {
        if let Some(t_title) = thread_titles.get(tid) {
            if t_title.eq_ignore_ascii_case(&agent_name) {
                format!(
                    "{agent_name} · {}",
                    c_runs
                        .first()
                        .map(|r| r.trigger_source.as_str())
                        .unwrap_or("run")
                )
            } else {
                t_title.clone()
            }
        } else {
            derive_event_trace_title(&c_events, &agent_name)
        }
    } else if let Some(first_run) = c_runs.first() {
        format!("{agent_name} · {}", first_run.trigger_source)
    } else {
        derive_event_trace_title(&c_events, &agent_name)
    };

    let status = derive_trace_status(&c_runs, &c_events);
    let run_count = c_runs.len();
    let has_runs = run_count > 0;
    let dry_run = c_runs.iter().any(|r| r.dry_run);
    let usage = merge_run_usages(&c_runs);

    CorrelationTrace {
        correlation_id,
        mission_id,
        title,
        agent_id,
        agent_name,
        status,
        has_runs,
        dry_run,
        thread_id,
        duration_ms,
        usage,
        started_at,
        max_hop,
        run_count,
        runs: c_runs,
        events: c_events,
    }
}

pub(super) async fn list_traces(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    let runs = match rt.db.list_runs(150) {
        Ok(r) => r,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };
    let events = match rt.db.list_events(300) {
        Ok(e) => e,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };
    let thread_titles = match rt.db.list_thread_titles_map() {
        Ok(t) => t,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };
    let agent_names: HashMap<String, String> = rt
        .list_agent_summaries()
        .into_iter()
        .map(|a| (a.id, a.name))
        .collect();

    let mut run_to_corr: HashMap<String, String> = HashMap::new();
    let mut grouped: HashMap<String, (Vec<RunRecord>, Vec<BusEvent>)> = HashMap::new();
    for run in runs {
        run_to_corr.insert(run.id.clone(), run.correlation_id.clone());
        grouped
            .entry(run.correlation_id.clone())
            .or_insert_with(|| (Vec::new(), Vec::new()))
            .0
            .push(run);
    }
    for ev in events {
        let target_corr = ev
            .run_id
            .as_deref()
            .and_then(|rid| run_to_corr.get(rid))
            .cloned()
            .unwrap_or_else(|| ev.correlation.correlation_id.clone());
        grouped
            .entry(target_corr)
            .or_insert_with(|| (Vec::new(), Vec::new()))
            .1
            .push(ev);
    }

    let mut traces: Vec<CorrelationTrace> = grouped
        .into_iter()
        .map(|(correlation_id, (c_runs, c_events))| {
            build_correlation_trace(
                correlation_id,
                c_runs,
                c_events,
                &thread_titles,
                &agent_names,
            )
        })
        .collect();

    traces.sort_by(|a, b| b.started_at.cmp(&a.started_at));
    traces.truncate(60);

    (StatusCode::OK, Json(traces)).into_response()
}

pub(super) async fn get_trace_by_correlation(
    State(rt): State<Arc<AgentRuntime>>,
    Path(correlation_id): Path<String>,
) -> impl IntoResponse {
    let trimmed = correlation_id.trim();
    if trimmed.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "correlation_id cannot be empty" })),
        )
            .into_response();
    }

    let events = match rt.db.list_events_by_correlation(trimmed, 500) {
        Ok(e) => e,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };
    let runs = match rt.db.list_runs_by_correlation(trimmed, 100) {
        Ok(r) => r,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };
    if events.is_empty() && runs.is_empty() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("trace `{trimmed}` not found") })),
        )
            .into_response();
    }

    let thread_titles = match rt.db.list_thread_titles_map() {
        Ok(t) => t,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };
    let agent_names: HashMap<String, String> = rt
        .list_agent_summaries()
        .into_iter()
        .map(|a| (a.id, a.name))
        .collect();

    let trace = build_correlation_trace(
        trimmed.to_string(),
        runs,
        events,
        &thread_titles,
        &agent_names,
    );
    (StatusCode::OK, Json(trace)).into_response()
}

fn merge_run_usages(runs: &[RunRecord]) -> Option<jarvis_core::UsageSummary> {
    let mut merged = jarvis_core::UsageSummary::default();
    let mut has_any = false;
    let mut premium_sum = 0.0_f64;
    let mut has_premium = false;
    let mut ai_credits_sum = 0.0_f64;
    let mut any_ai_credits = false;
    let mut all_ai_credits_complete = true;
    let mut by_model: HashMap<(String, bool), jarvis_core::ModelUsageBreakdown> = HashMap::new();

    for run in runs {
        let Some(ref u) = run.usage else {
            continue;
        };
        if u.calls == 0 {
            continue;
        }
        has_any = true;
        merged.calls = merged.calls.saturating_add(u.calls);
        merged.input_tokens = merged.input_tokens.saturating_add(u.input_tokens);
        merged.output_tokens = merged.output_tokens.saturating_add(u.output_tokens);
        merged.cache_read_tokens = merged.cache_read_tokens.saturating_add(u.cache_read_tokens);
        merged.cache_write_tokens = merged.cache_write_tokens.saturating_add(u.cache_write_tokens);
        merged.reasoning_tokens = merged.reasoning_tokens.saturating_add(u.reasoning_tokens);
        merged.total_tokens = merged.total_tokens.saturating_add(u.total_tokens);
        merged.subagent_tokens = merged.subagent_tokens.saturating_add(u.subagent_tokens);
        merged.subagent_calls = merged.subagent_calls.saturating_add(u.subagent_calls);
        merged.has_byok |= u.has_byok;
        merged.has_copilot |= u.has_copilot;

        if let Some(p) = u.premium_requests {
            premium_sum += p;
            has_premium = true;
        }
        if let Some(c) = u.ai_credits {
            ai_credits_sum += c;
            any_ai_credits = true;
            if u.ai_credits_status.as_deref() != Some("complete") {
                all_ai_credits_complete = false;
            }
        } else {
            all_ai_credits_complete = false;
        }

        for m in &u.by_model {
            let entry = by_model
                .entry((m.model.clone(), m.is_byok))
                .or_insert_with(|| jarvis_core::ModelUsageBreakdown {
                    model: m.model.clone(),
                    is_byok: m.is_byok,
                    ..Default::default()
                });
            entry.calls = entry.calls.saturating_add(m.calls);
            entry.input_tokens = entry.input_tokens.saturating_add(m.input_tokens);
            entry.output_tokens = entry.output_tokens.saturating_add(m.output_tokens);
            entry.cache_read_tokens = entry.cache_read_tokens.saturating_add(m.cache_read_tokens);
            entry.cache_write_tokens = entry.cache_write_tokens.saturating_add(m.cache_write_tokens);
            entry.reasoning_tokens = entry.reasoning_tokens.saturating_add(m.reasoning_tokens);
            entry.total_tokens = entry.total_tokens.saturating_add(m.total_tokens);
            if let Some(p) = m.premium_requests {
                entry.premium_requests = Some(entry.premium_requests.unwrap_or(0.0) + p);
            }
            if let Some(c) = m.ai_credits {
                entry.ai_credits = Some(entry.ai_credits.unwrap_or(0.0) + c);
            }
        }
    }

    if !has_any {
        return None;
    }

    merged.premium_requests = has_premium.then_some(premium_sum);
    if any_ai_credits {
        merged.ai_credits = Some(ai_credits_sum);
        merged.ai_credits_status = Some(
            if all_ai_credits_complete && !merged.has_byok {
                "complete"
            } else {
                "partial"
            }
            .to_string(),
        );
    } else {
        merged.ai_credits_status = Some("unavailable".to_string());
    }

    let mut models: Vec<jarvis_core::ModelUsageBreakdown> = by_model.into_values().collect();
    models.sort_by(|a, b| {
        b.total_tokens
            .cmp(&a.total_tokens)
            .then_with(|| a.model.cmp(&b.model))
    });
    merged.by_model = models;
    Some(merged)
}

pub(super) async fn cleanup_orphaned_traces(
    State(rt): State<Arc<AgentRuntime>>,
) -> impl IntoResponse {
    match rt.db.cleanup_orphaned_events() {
        Ok(deleted_events) => (
            StatusCode::OK,
            Json(json!({ "deleted_events": deleted_events })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn replay_run(
    State(rt): State<Arc<AgentRuntime>>,
    Path(run_id): Path<String>,
    body: Option<Json<ReplayRunRequest>>,
) -> impl IntoResponse {
    let dry_run = body.map(|Json(r)| r.dry_run).unwrap_or(true);
    match rt.replay_run(&run_id, dry_run).await {
        Ok(run) => (StatusCode::OK, Json(json!(run))).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn cancel_run(
    State(rt): State<Arc<AgentRuntime>>,
    Path(run_id): Path<String>,
    body: Option<Json<CancelRunRequest>>,
) -> impl IntoResponse {
    let reason = body.and_then(|Json(r)| r.reason);
    let canceled_run_ids = rt.cancel_run(&run_id, reason);
    (
        StatusCode::OK,
        Json(json!({
            "run_id": run_id,
            "status": "canceled",
            "canceled_run_ids": canceled_run_ids,
            "canceled_task_ids": [],
        })),
    )
}

pub(super) async fn get_run_audit_bundle(
    State(rt): State<Arc<AgentRuntime>>,
    Path(run_id): Path<String>,
) -> impl IntoResponse {
    match rt.build_run_audit_bundle(&run_id) {
        Ok(Some(bundle)) => (StatusCode::OK, Json(bundle)).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("run `{run_id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn list_runs(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match rt.db.list_runs(50) {
        Ok(runs) => (StatusCode::OK, Json(json!(runs))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn list_subagents(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<SubagentsQuery>,
) -> impl IntoResponse {
    match rt.db.list_subagent_runs(q.thread_id.as_deref(), q.limit) {
        Ok(list) => (StatusCode::OK, Json(json!(list))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn get_subagent(
    State(rt): State<Arc<AgentRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match rt.db.get_subagent_run(&id) {
        Ok(Some(record)) => (StatusCode::OK, Json(json!(record))).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("subagent `{id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn list_a2a_tasks() -> impl IntoResponse {
    Json(json!([]))
}

pub(super) async fn list_a2a_agents(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    let cards: Vec<_> = rt
        .list_agent_summaries()
        .into_iter()
        .map(|agent| {
            json!({
                "id": agent.id,
                "name": agent.name,
                "description": agent.description,
                "version": agent.version,
                "protocolVersion": "a2a/1.0",
                "url": format!("http://{}/api/agents/{}/trigger", rt.cfg.daemon.bind_addr, agent.id),
                "capabilities": {
                    "streaming": false,
                    "pushNotifications": false,
                    "stateTransitionHistory": true,
                },
                "skills": agent.tools.iter().map(|t| json!({
                    "id": t,
                    "name": t,
                    "description": format!("Jarvis tool `{t}`"),
                    "tags": [agent.id],
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    Json(cards)
}

pub(super) async fn get_global_usage(
    State(rt): State<Arc<AgentRuntime>>,
    Query(query): Query<UsageSummaryQuery>,
) -> impl IntoResponse {
    let range = query.range.as_deref().unwrap_or("7d");
    let agent_names: HashMap<String, String> = rt
        .list_agent_summaries()
        .into_iter()
        .map(|a| (a.id, a.name))
        .collect();
    match rt.db.get_global_usage(range, &agent_names) {
        Ok(resp) => (StatusCode::OK, Json(json!(resp))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn get_usage_quota(
    State(rt): State<Arc<AgentRuntime>>,
    Query(query): Query<UsageQuotaQuery>,
) -> impl IntoResponse {
    let force_refresh = query.refresh.unwrap_or(false);
    let quota = rt.get_account_quota(force_refresh).await;
    (StatusCode::OK, Json(json!(quota))).into_response()
}

pub(super) async fn get_metrics(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    let run_summary = match rt.db.get_run_metrics_summary() {
        Ok(s) => s,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };
    let approval_summary = match rt.db.get_approval_metrics_summary() {
        Ok(s) => s,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };
    let db_memories = match rt.db.count_memories() {
        Ok(c) => c,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };
    let active_standing_rules = match rt.db.list_standing_rules(None, true) {
        Ok(v) => v.len(),
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };
    let wiki_pages = rt.kb.overview().map(|o| o.stats.wiki_count).unwrap_or(0);
    let semantic_memories = wiki_pages + db_memories;

    let agent_names: HashMap<String, String> = rt
        .list_agent_summaries()
        .into_iter()
        .map(|a| (a.id, a.name))
        .collect();

    let approval_rate_pct = if approval_summary.decided > 0 {
        Some(
            ((approval_summary.approved as f64 / approval_summary.decided as f64) * 1000.0)
                .round()
                / 10.0,
        )
    } else {
        None
    };

    let mut per_agent: Vec<_> = run_summary
        .per_agent
        .into_iter()
        .map(|row| {
            let avg_steps = if row.total_runs > 0 {
                ((row.total_steps as f64 / row.total_runs as f64) * 10.0).round() / 10.0
            } else {
                0.0
            };
            let name = agent_names
                .get(&row.agent_id)
                .cloned()
                .unwrap_or_else(|| row.agent_id.clone());
            json!({
                "agent_id": row.agent_id,
                "name": name,
                "total_runs": row.total_runs,
                "completed": row.completed,
                "failed": row.failed,
                "avg_steps": avg_steps,
            })
        })
        .collect();
    per_agent.sort_by(|a, b| {
        b.get("total_runs")
            .and_then(|v| v.as_u64())
            .cmp(&a.get("total_runs").and_then(|v| v.as_u64()))
    });

    let (notif_delivered, notif_failed) = crate::notifications::delivery_counters();

    (
        StatusCode::OK,
        Json(json!({
            "total_runs": run_summary.total_runs,
            "completed": run_summary.completed,
            "failed": run_summary.failed,
            "waiting_approval": run_summary.waiting_approval,
            "dry_runs": run_summary.dry_runs,
            "avg_duration_ms": run_summary.avg_duration_ms,
            "approval_rate_pct": approval_rate_pct,
            "decided_approvals": approval_summary.decided,
            "semantic_memories": semantic_memories,
            "active_standing_rules": active_standing_rules,
            "notification_deliveries_ok": notif_delivered,
            "notification_deliveries_failed": notif_failed,
            "notifications": {
                "delivered": notif_delivered,
                "failed": notif_failed,
            },
            "per_agent": per_agent,
        })),
    )
        .into_response()
}

pub(super) async fn list_events(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<EventsQuery>,
) -> impl IntoResponse {
    let limit = q.limit.unwrap_or(100).clamp(1, 1000);
    let result = match q.after_seq {
        Some(after_seq) => rt.db.list_events_after_seq(after_seq, limit),
        None => rt.db.list_events(limit),
    };
    match result {
        Ok(events) => (StatusCode::OK, Json(json!(events))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn list_automation_events(
    State(rt): State<Arc<AgentRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let agent = match rt.get_agent(&id) {
        Ok(agent) => agent,
        Err(_) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": format!("automation `{id}` not found") })),
            )
                .into_response();
        }
    };

    let mut patterns: Vec<String> = Vec::new();
    let mut has_watch_folder = false;
    for trigger in &agent.meta.triggers {
        match trigger {
            TriggerSpec::Event { topic } => {
                let trimmed = topic.trim();
                if !trimmed.is_empty() {
                    patterns.push(trimmed.to_string());
                }
            }
            TriggerSpec::WatchFolder { .. } => {
                has_watch_folder = true;
            }
            _ => {}
        }
    }
    if has_watch_folder {
        patterns.push(format!("watch.{}", agent.meta.id));
    }

    if patterns.is_empty() {
        return (
            StatusCode::OK,
            Json(json!({ "events": Vec::<BusEvent>::new() })),
        )
            .into_response();
    }

    match rt.db.list_events(250) {
        Ok(events) => {
            let matched: Vec<BusEvent> = events
                .into_iter()
                .filter(|ev| patterns.iter().any(|pat| event_topic_matches(pat, &ev.topic)))
                .take(10)
                .collect();
            (StatusCode::OK, Json(json!({ "events": matched }))).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn get_event_recipes(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    let bind_addr = rt.cfg.daemon.bind_addr.clone();
    let base = format!("http://{bind_addr}");
    let inbox_secret_required = rt.secrets.is_configured(&rt.cfg.security.inbox_secret_env);

    let recipes = vec![
        WebhookRecipeItem {
            id: "power-automate-outlook".to_string(),
            label: "Power Automate · Outlook Email".to_string(),
            source: "outlook".to_string(),
            topic_pattern: "inbox.outlook.*".to_string(),
            url: format!("{base}/api/inbox/outlook"),
            sample_payload: json!({
                "event_type": "email_received",
                "sender": "alice@contoso.com",
                "title": "Q4 Launch Plan",
                "message": "Please review the attached launch checklist before 4pm.",
                "metadata": { "importance": "high" }
            }),
        },
        WebhookRecipeItem {
            id: "jira-webhook".to_string(),
            label: "Jira · Issue Assigned / Commented".to_string(),
            source: "jira".to_string(),
            topic_pattern: "inbox.jira.*".to_string(),
            url: format!("{base}/api/inbox/jira"),
            sample_payload: json!({
                "external_id": "PROJ-142",
                "event_type": "issue_assigned",
                "sender": "jira-bot",
                "title": "PROJ-142: Fix retry backoff",
                "message": "Issue PROJ-142 was assigned to you."
            }),
        },
        WebhookRecipeItem {
            id: "github-webhook".to_string(),
            label: "GitHub · PR Review / Mention".to_string(),
            source: "github".to_string(),
            topic_pattern: "inbox.github.*".to_string(),
            url: format!("{base}/api/inbox/github"),
            sample_payload: json!({
                "external_id": "org/repo#42",
                "event_type": "pr_review_requested",
                "sender": "octocat",
                "title": "PR #42: Add watch-folder trigger",
                "message": "Review requested on org/repo#42."
            }),
        },
        WebhookRecipeItem {
            id: "custom-webhook".to_string(),
            label: "Custom Webhook · Any External System".to_string(),
            source: "custom".to_string(),
            topic_pattern: "inbox.custom.*".to_string(),
            url: format!("{base}/api/inbox/custom"),
            sample_payload: json!({
                "event_type": "alert",
                "sender": "monitoring",
                "title": "Build Pipeline Alert",
                "message": "Nightly build finished with 0 warnings."
            }),
        },
    ];

    let mut active_event_agents: Vec<String> = Vec::new();
    let mut active_watch_agents: Vec<String> = Vec::new();
    if let Ok(guard) = rt.agents.read() {
        for agent in guard.values() {
            if !agent.meta.enabled || agent.meta.archived {
                continue;
            }
            if agent
                .meta
                .triggers
                .iter()
                .any(|t| matches!(t, TriggerSpec::Event { .. }))
            {
                active_event_agents.push(agent.meta.id.clone());
            }
            if agent
                .meta
                .triggers
                .iter()
                .any(|t| matches!(t, TriggerSpec::WatchFolder { .. }))
            {
                active_watch_agents.push(agent.meta.id.clone());
            }
        }
    }
    active_event_agents.sort();
    active_watch_agents.sort();

    Json(EventRecipesResponse {
        bind_addr,
        inbox_secret_required,
        inbox_secret_header: "X-Jarvis-Inbox-Secret".to_string(),
        recipes,
        active_event_agents,
        active_watch_agents,
    })
}

pub(super) async fn publish_test_event(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<TestEventRequest>,
) -> impl IntoResponse {
    let topic = req.topic.trim().to_string();
    if topic.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "event topic cannot be empty" })),
        )
            .into_response();
    }

    let mut matched_agents: Vec<String> = Vec::new();
    if let Ok(guard) = rt.agents.read() {
        for agent in guard.values() {
            if !agent.meta.enabled || agent.meta.archived {
                continue;
            }
            let matched = agent.meta.triggers.iter().any(|t| match t {
                TriggerSpec::Event { topic: pat } => event_topic_matches(pat, &topic),
                _ => false,
            });
            if matched {
                matched_agents.push(agent.meta.id.clone());
            }
        }
    }
    matched_agents.sort();

    let payload = if req.payload.is_null() {
        json!({
            "synthetic": true,
            "source": req.source.unwrap_or_else(|| "test_event".to_string()),
        })
    } else if let Some(source) = req.source.filter(|s| !s.trim().is_empty()) {
        json!({
            "synthetic": true,
            "source": source,
            "data": req.payload,
        })
    } else {
        req.payload
    };

    let event = BusEvent::new(
        topic.clone(),
        EventKind::InboxEventReceived,
        None,
        None,
        None,
        CorrelationContext::root(),
        payload,
    );
    let event_id = event.id.clone();
    if let Err(err) = rt.bus.publish(event) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response();
    }

    (
        StatusCode::OK,
        Json(json!(TestEventResponse {
            published: true,
            event_id,
            topic,
            matched_agents,
        })),
    )
        .into_response()
}
