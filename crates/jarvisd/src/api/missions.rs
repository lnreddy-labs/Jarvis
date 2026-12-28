use super::default_true_bool;
use crate::db::missions::{DeliverableListFilter, MissionListFilter};
use crate::missions::MissionService;
use crate::state::AgentRuntime;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use jarvis_core::{
    AddSwarmWorkerRequest, BusEvent, CancelMissionRequest, CompleteMissionRequest,
    CorrelationContext, CreateMissionDeliverableRequest, CreateMissionRequest, CreateSwarmRequest,
    DeliverableKind, DeliverableStatus, EventKind, FailMissionRequest, MergeSwarmWorktreeRequest,
    MissionMode, MissionSource, MissionStatus, PostSwarmMessageRequest, ResumeMissionRequest,
    RetrySwarmWorkerRequest, SaveDeliverableToWikiRequest, StopSwarmRequest,
    UpdateMissionBudgetRequest, UpdateMissionDeliverableRequest, UpdateMissionRequest,
    UpdateSwarmStatusRequest, UpdateSwarmWorkerModelRequest,
};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Phase 2 Missions & Deliverables REST Endpoints
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(super) struct ListMissionsQuery {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    owner_agent_id: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    search: Option<String>,
    #[serde(default = "default_true_bool")]
    include_terminal: bool,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct DeleteMissionQuery {
    #[serde(default)]
    force: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct MissionEventsQuery {
    #[serde(default)]
    since_seq: Option<i64>,
    #[serde(default = "default_events_limit")]
    limit: usize,
}

fn default_events_limit() -> usize {
    100
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ListDeliverablesQuery {
    #[serde(default)]
    mission_id: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

fn parse_mission_status_opt(raw: Option<&str>) -> Option<MissionStatus> {
    let trimmed = raw?.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed == "all" {
        return None;
    }
    match trimmed.as_str() {
        "queued" => Some(MissionStatus::Queued),
        "running" => Some(MissionStatus::Running),
        "waiting_approval" => Some(MissionStatus::WaitingApproval),
        "waiting_input" => Some(MissionStatus::WaitingInput),
        "paused_budget" => Some(MissionStatus::PausedBudget),
        "interrupted" => Some(MissionStatus::Interrupted),
        "completed" => Some(MissionStatus::Completed),
        "failed" => Some(MissionStatus::Failed),
        "canceled" => Some(MissionStatus::Canceled),
        _ => None,
    }
}

fn parse_mission_mode_opt(raw: Option<&str>) -> Option<MissionMode> {
    let trimmed = raw?.trim().to_ascii_lowercase();
    match trimmed.as_str() {
        "single" => Some(MissionMode::Single),
        "swarm" => Some(MissionMode::Swarm),
        _ => None,
    }
}

fn parse_mission_source_opt(raw: Option<&str>) -> Option<MissionSource> {
    let trimmed = raw?.trim().to_ascii_lowercase();
    match trimmed.as_str() {
        "chat" => Some(MissionSource::Chat),
        "automation" => Some(MissionSource::Automation),
        "inbox" => Some(MissionSource::Inbox),
        "task" => Some(MissionSource::Task),
        "api" => Some(MissionSource::Api),
        "manual" => Some(MissionSource::Manual),
        _ => None,
    }
}

fn parse_deliverable_kind_opt(raw: Option<&str>) -> Option<DeliverableKind> {
    let trimmed = raw?.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed == "all" {
        return None;
    }
    match trimmed.as_str() {
        "markdown_report" => Some(DeliverableKind::MarkdownReport),
        "file_artifact" => Some(DeliverableKind::FileArtifact),
        "git_diff" => Some(DeliverableKind::GitDiff),
        "wiki_page" => Some(DeliverableKind::WikiPage),
        "pr_review" => Some(DeliverableKind::PrReview),
        "external_link" => Some(DeliverableKind::ExternalLink),
        "json_data" => Some(DeliverableKind::JsonData),
        "table_csv" => Some(DeliverableKind::TableCsv),
        _ => None,
    }
}

fn parse_deliverable_status_opt(raw: Option<&str>) -> Option<DeliverableStatus> {
    let trimmed = raw?.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed == "all" {
        return None;
    }
    match trimmed.as_str() {
        "draft" => Some(DeliverableStatus::Draft),
        "ready" => Some(DeliverableStatus::Ready),
        "approved" => Some(DeliverableStatus::Approved),
        "superseded" => Some(DeliverableStatus::Superseded),
        "archived" => Some(DeliverableStatus::Archived),
        _ => None,
    }
}

pub(super) async fn list_missions(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<ListMissionsQuery>,
) -> impl IntoResponse {
    let status = parse_mission_status_opt(q.status.as_deref());
    let mode = parse_mission_mode_opt(q.mode.as_deref());
    let source = parse_mission_source_opt(q.source.as_deref());
    let owner_agent_id = q
        .owner_agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let search = q
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());

    let filter = MissionListFilter {
        status,
        mode,
        owner_agent_id,
        source,
        include_terminal: q.include_terminal || status.is_some_and(|s| s.is_terminal()),
        // Defer limit until after search filtering when `search` is present
        limit: if search.is_some() { None } else { q.limit },
    };

    let svc = MissionService::new(Arc::clone(&rt));
    match svc.list_missions(&filter) {
        Ok(mut missions) => {
            if let Some(ref needle) = search {
                missions.retain(|m| {
                    m.title.to_ascii_lowercase().contains(needle)
                        || m.goal.to_ascii_lowercase().contains(needle)
                        || m.owner_agent_id.to_ascii_lowercase().contains(needle)
                        || m.summary
                            .as_deref()
                            .is_some_and(|s| s.to_ascii_lowercase().contains(needle))
                        || m.source_ref
                            .as_deref()
                            .is_some_and(|s| s.to_ascii_lowercase().contains(needle))
                });
                if let Some(lim) = q.limit {
                    missions.truncate(lim.clamp(1, 500));
                }
            }
            (StatusCode::OK, Json(json!(missions))).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn create_mission(
    State(rt): State<Arc<AgentRuntime>>,
    headers: HeaderMap,
    Json(req): Json<CreateMissionRequest>,
) -> impl IntoResponse {
    let header_key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let svc = MissionService::new(Arc::clone(&rt));
    match svc.create_mission(req, header_key).await {
        Ok(resp) => {
            let status = if resp.deduplicated {
                StatusCode::OK
            } else {
                StatusCode::CREATED
            };
            (status, Json(json!(resp))).into_response()
        }
        Err(err) => {
            let msg = err.to_string();
            let status = if msg.contains("idempotency_key_conflict") || msg.contains("conflict") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "error": msg }))).into_response()
        }
    }
}

pub(super) async fn get_mission(
    State(rt): State<Arc<AgentRuntime>>,
    Path(mission_id): Path<String>,
) -> impl IntoResponse {
    let svc = MissionService::new(Arc::clone(&rt));
    match svc.get_mission_detail(&mission_id) {
        Ok(Some(detail)) => (StatusCode::OK, Json(json!(detail))).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("mission `{mission_id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn update_mission(
    State(rt): State<Arc<AgentRuntime>>,
    Path(mission_id): Path<String>,
    Json(req): Json<UpdateMissionRequest>,
) -> impl IntoResponse {
    let svc = MissionService::new(Arc::clone(&rt));
    match svc.update_mission(&mission_id, req).await {
        Ok(Some(mission)) => (StatusCode::OK, Json(json!(mission))).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("mission `{mission_id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn delete_mission(
    State(rt): State<Arc<AgentRuntime>>,
    Path(mission_id): Path<String>,
    Query(q): Query<DeleteMissionQuery>,
) -> impl IntoResponse {
    let svc = MissionService::new(Arc::clone(&rt));
    match svc.delete_mission(&mission_id, q.force).await {
        Ok(true) => (
            StatusCode::OK,
            Json(json!({ "deleted": true, "id": mission_id })),
        )
            .into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "deleted": false,
                "id": mission_id,
                "error": format!("mission `{mission_id}` not found"),
            })),
        )
            .into_response(),
        Err(err) => {
            let msg = err.to_string();
            let status = if msg.contains("active mission") || msg.contains("force=true") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "error": msg }))).into_response()
        }
    }
}

pub(super) async fn resume_mission(
    State(rt): State<Arc<AgentRuntime>>,
    Path(mission_id): Path<String>,
    body: Option<Json<ResumeMissionRequest>>,
) -> impl IntoResponse {
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let svc = MissionService::new(Arc::clone(&rt));
    match svc.resume_mission(&mission_id, req).await {
        Ok(mission) => (StatusCode::OK, Json(json!(mission))).into_response(),
        Err(err) => {
            let msg = err.to_string();
            let status = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else if msg.contains("requires `budget_override`")
                || msg.contains("does not strictly raise")
            {
                StatusCode::BAD_REQUEST
            } else if msg.contains("cannot be resumed") || msg.contains("invalid mission status") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "error": msg }))).into_response()
        }
    }
}

pub(super) async fn cancel_mission(
    State(rt): State<Arc<AgentRuntime>>,
    Path(mission_id): Path<String>,
    body: Option<Json<CancelMissionRequest>>,
) -> impl IntoResponse {
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let svc = MissionService::new(Arc::clone(&rt));
    match svc.cancel_mission(&mission_id, req).await {
        Ok(mission) => (StatusCode::OK, Json(json!(mission))).into_response(),
        Err(err) => {
            let msg = err.to_string();
            let status = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else if msg.contains("invalid mission status") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "error": msg }))).into_response()
        }
    }
}

pub(super) async fn fail_mission(
    State(rt): State<Arc<AgentRuntime>>,
    Path(mission_id): Path<String>,
    body: Option<Json<FailMissionRequest>>,
) -> impl IntoResponse {
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let svc = MissionService::new(Arc::clone(&rt));
    match svc.fail_mission(&mission_id, req).await {
        Ok(mission) => (StatusCode::OK, Json(json!(mission))).into_response(),
        Err(err) => {
            let msg = err.to_string();
            let status = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else if msg.contains("invalid mission status") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "error": msg }))).into_response()
        }
    }
}

pub(super) async fn complete_mission(
    State(rt): State<Arc<AgentRuntime>>,
    Path(mission_id): Path<String>,
    body: Option<Json<CompleteMissionRequest>>,
) -> impl IntoResponse {
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let svc = MissionService::new(Arc::clone(&rt));
    match svc.complete_mission(&mission_id, req).await {
        Ok(mission) => (StatusCode::OK, Json(json!(mission))).into_response(),
        Err(err) => {
            let msg = err.to_string();
            let status = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else if msg.contains("accept_partial") {
                StatusCode::BAD_REQUEST
            } else if msg.contains("invalid mission status") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "error": msg }))).into_response()
        }
    }
}

pub(super) async fn update_mission_budget(
    State(rt): State<Arc<AgentRuntime>>,
    Path(mission_id): Path<String>,
    Json(req): Json<UpdateMissionBudgetRequest>,
) -> impl IntoResponse {
    let svc = MissionService::new(Arc::clone(&rt));
    match svc.update_budget(&mission_id, req).await {
        Ok(Some(mission)) => (StatusCode::OK, Json(json!(mission))).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("mission `{mission_id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn list_mission_events(
    State(rt): State<Arc<AgentRuntime>>,
    Path(mission_id): Path<String>,
    Query(q): Query<MissionEventsQuery>,
) -> impl IntoResponse {
    let svc = MissionService::new(Arc::clone(&rt));
    match svc.get_mission(&mission_id) {
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": format!("mission `{mission_id}` not found") })),
            )
                .into_response();
        }
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
        Ok(Some(_)) => {}
    }

    match svc.list_mission_events(&mission_id, q.since_seq, q.limit.clamp(1, 500)) {
        Ok(events) => (StatusCode::OK, Json(json!(events))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn list_mission_deliverables(
    State(rt): State<Arc<AgentRuntime>>,
    Path(mission_id): Path<String>,
) -> impl IntoResponse {
    let svc = MissionService::new(Arc::clone(&rt));
    match svc.get_mission(&mission_id) {
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": format!("mission `{mission_id}` not found") })),
            )
                .into_response();
        }
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
        Ok(Some(_)) => {}
    }

    match svc.list_deliverables(&DeliverableListFilter {
        mission_id: Some(mission_id),
        ..Default::default()
    }) {
        Ok(items) => (StatusCode::OK, Json(json!(items))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn create_mission_deliverable(
    State(rt): State<Arc<AgentRuntime>>,
    Path(mission_id): Path<String>,
    Json(req): Json<CreateMissionDeliverableRequest>,
) -> impl IntoResponse {
    let svc = MissionService::new(Arc::clone(&rt));
    match svc.get_mission(&mission_id) {
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": format!("mission `{mission_id}` not found") })),
            )
                .into_response();
        }
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
        Ok(Some(_)) => {}
    }

    match svc.record_deliverable(&mission_id, req) {
        Ok(deliverable) => (StatusCode::CREATED, Json(json!(deliverable))).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn update_mission_deliverable(
    State(rt): State<Arc<AgentRuntime>>,
    Path((mission_id, deliverable_id)): Path<(String, String)>,
    Json(req): Json<UpdateMissionDeliverableRequest>,
) -> impl IntoResponse {
    let svc = MissionService::new(Arc::clone(&rt));
    match svc.update_deliverable(&mission_id, &deliverable_id, req) {
        Ok(Some(deliverable)) => (StatusCode::OK, Json(json!(deliverable))).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("deliverable `{deliverable_id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn delete_mission_deliverable(
    State(rt): State<Arc<AgentRuntime>>,
    Path((_mission_id, deliverable_id)): Path<(String, String)>,
) -> impl IntoResponse {
    delete_deliverable_inner(rt, deliverable_id)
}

pub(super) async fn delete_deliverable_by_id(
    State(rt): State<Arc<AgentRuntime>>,
    Path(deliverable_id): Path<String>,
) -> impl IntoResponse {
    delete_deliverable_inner(rt, deliverable_id)
}

fn delete_deliverable_inner(
    rt: Arc<AgentRuntime>,
    deliverable_id: String,
) -> axum::response::Response {
    let svc = MissionService::new(rt);
    match svc.delete_deliverable(&deliverable_id) {
        Ok(true) => (
            StatusCode::OK,
            Json(json!({ "deleted": true, "id": deliverable_id })),
        )
            .into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "deleted": false,
                "id": deliverable_id,
                "error": format!("deliverable `{deliverable_id}` not found"),
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn list_deliverables(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<ListDeliverablesQuery>,
) -> impl IntoResponse {
    let filter = DeliverableListFilter {
        mission_id: q
            .mission_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        kind: parse_deliverable_kind_opt(q.kind.as_deref()),
        status: parse_deliverable_status_opt(q.status.as_deref()),
        limit: q.limit.map(|l| l.clamp(1, 500)),
    };
    let svc = MissionService::new(Arc::clone(&rt));
    match svc.list_deliverables(&filter) {
        Ok(items) => (StatusCode::OK, Json(json!(items))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn save_deliverable_to_wiki(
    State(rt): State<Arc<AgentRuntime>>,
    Path(deliverable_id): Path<String>,
    body: Option<Json<SaveDeliverableToWikiRequest>>,
) -> impl IntoResponse {
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let svc = MissionService::new(Arc::clone(&rt));
    match svc.save_deliverable_to_wiki(&deliverable_id, req).await {
        Ok(resp) => {
            rt.bus.publish_ephemeral(BusEvent::new(
                "control_plane.kb_updated",
                EventKind::CustomTopic,
                None,
                resp.compile_thread_id.clone(),
                resp.compile_run_id.clone(),
                CorrelationContext::root(),
                json!({
                    "path": resp.saved_path,
                    "source": "deliverable_save_to_wiki",
                    "deliverable_id": deliverable_id,
                }),
            ));
            (StatusCode::OK, Json(json!(resp))).into_response()
        }
        Err(err) => {
            let msg = err.to_string();
            let status = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "error": msg }))).into_response()
        }
    }
}

// ---------------------------------------------------------------------------
// Multi-Agent Swarm REST Endpoints (Preserved 1:1)
// ---------------------------------------------------------------------------

pub(super) async fn list_swarms(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match rt.db.list_swarms() {
        Ok(swarms) => (StatusCode::OK, Json(json!(swarms))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn create_swarm(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<CreateSwarmRequest>,
) -> impl IntoResponse {
    match crate::missions::swarm::create_swarm_with_source(&rt, req, MissionSource::Api).await {
        Ok(detail) => (StatusCode::OK, Json(json!(detail))).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct GetSwarmQuery {
    #[serde(default)]
    before_seq: Option<i64>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct RemoveSwarmWorkerQuery {
    #[serde(default)]
    force: bool,
}

pub(super) async fn get_swarm(
    State(rt): State<Arc<AgentRuntime>>,
    Path(swarm_id): Path<String>,
    Query(q): Query<GetSwarmQuery>,
) -> impl IntoResponse {
    let limit = q.limit.unwrap_or(200).clamp(1, 500);
    match crate::missions::swarm::get_swarm_detail_paginated(&rt, &swarm_id, q.before_seq, limit) {
        Ok(Some(detail)) => (StatusCode::OK, Json(json!(detail))).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("swarm `{swarm_id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn update_swarm_status(
    State(rt): State<Arc<AgentRuntime>>,
    Path(swarm_id): Path<String>,
    Json(req): Json<UpdateSwarmStatusRequest>,
) -> impl IntoResponse {
    match crate::missions::swarm::update_swarm_status(&rt, &swarm_id, &req.status).await {
        Ok(Some(swarm)) => (StatusCode::OK, Json(json!(swarm))).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("swarm `{swarm_id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn stop_swarm(
    State(rt): State<Arc<AgentRuntime>>,
    Path(swarm_id): Path<String>,
    req: Option<Json<StopSwarmRequest>>,
) -> impl IntoResponse {
    let payload = req.map(|Json(r)| r).unwrap_or_default();
    match crate::missions::swarm::stop_swarm(
        &rt,
        &swarm_id,
        payload.reason.as_deref(),
        payload.status.as_deref(),
    )
    .await
    {
        Ok(Some(swarm)) => (StatusCode::OK, Json(json!(swarm))).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("swarm `{swarm_id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn delete_swarm(
    State(rt): State<Arc<AgentRuntime>>,
    Path(swarm_id): Path<String>,
) -> impl IntoResponse {
    match crate::missions::swarm::delete_swarm(&rt, &swarm_id).await {
        Ok(Some(_)) => (
            StatusCode::OK,
            Json(json!({ "deleted": true, "id": swarm_id })),
        )
            .into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "deleted": false,
                "id": swarm_id,
                "error": format!("swarm `{swarm_id}` not found"),
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn add_swarm_worker(
    State(rt): State<Arc<AgentRuntime>>,
    Path(swarm_id): Path<String>,
    Json(req): Json<AddSwarmWorkerRequest>,
) -> impl IntoResponse {
    match crate::missions::swarm::add_worker(&rt, &swarm_id, req).await {
        Ok(worker) => (StatusCode::OK, Json(json!(worker))).into_response(),
        Err(err) => {
            let msg = err.to_string();
            let status = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "error": msg }))).into_response()
        }
    }
}

pub(super) async fn stop_swarm_worker(
    State(rt): State<Arc<AgentRuntime>>,
    Path((swarm_id, worker_id)): Path<(String, String)>,
) -> impl IntoResponse {
    match crate::missions::swarm::stop_worker(&rt, &swarm_id, &worker_id).await {
        Ok(worker) => (StatusCode::OK, Json(json!(worker))).into_response(),
        Err(err) => {
            let msg = err.to_string();
            let status = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "error": msg }))).into_response()
        }
    }
}

pub(super) async fn retry_swarm_worker(
    State(rt): State<Arc<AgentRuntime>>,
    Path((swarm_id, worker_id)): Path<(String, String)>,
    req: Option<Json<RetrySwarmWorkerRequest>>,
) -> impl IntoResponse {
    let payload = req.map(|Json(r)| r).unwrap_or_default();
    match crate::missions::swarm::retry_worker(
        &rt,
        &swarm_id,
        &worker_id,
        payload.instruction.as_deref(),
    )
    .await
    {
        Ok(worker) => (StatusCode::OK, Json(json!(worker))).into_response(),
        Err(err) => {
            let msg = err.to_string();
            let status = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "error": msg }))).into_response()
        }
    }
}

pub(super) async fn get_swarm_worker_diff(
    State(rt): State<Arc<AgentRuntime>>,
    Path((swarm_id, worker_id)): Path<(String, String)>,
) -> impl IntoResponse {
    match crate::missions::swarm::get_worker_worktree_diff(&rt, &swarm_id, &worker_id) {
        Ok(diff) => (StatusCode::OK, Json(json!(diff))).into_response(),
        Err(err) => {
            let msg = err.to_string();
            let status = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "error": msg }))).into_response()
        }
    }
}

pub(super) async fn merge_swarm_worker_worktree(
    State(rt): State<Arc<AgentRuntime>>,
    Path((swarm_id, worker_id)): Path<(String, String)>,
    req: Option<Json<MergeSwarmWorktreeRequest>>,
) -> impl IntoResponse {
    let payload = req.map(|Json(r)| r).unwrap_or_default();
    match crate::missions::swarm::merge_worker_worktree(&rt, &swarm_id, &worker_id, payload).await {
        Ok(result) => (StatusCode::OK, Json(json!(result))).into_response(),
        Err(err) => {
            let msg = err.to_string();
            let status = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "error": msg }))).into_response()
        }
    }
}

pub(super) async fn update_swarm_worker_model(
    State(rt): State<Arc<AgentRuntime>>,
    Path((swarm_id, worker_id)): Path<(String, String)>,
    Json(req): Json<UpdateSwarmWorkerModelRequest>,
) -> impl IntoResponse {
    match crate::missions::swarm::set_worker_model(
        &rt,
        &swarm_id,
        &worker_id,
        &req.model,
        req.reason.as_deref(),
        req.resume.unwrap_or(false),
    )
    .await
    {
        Ok(worker) => (StatusCode::OK, Json(json!(worker))).into_response(),
        Err(err) => {
            let msg = err.to_string();
            let status = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "error": msg }))).into_response()
        }
    }
}

pub(super) async fn remove_swarm_worker(
    State(rt): State<Arc<AgentRuntime>>,
    Path((swarm_id, worker_id)): Path<(String, String)>,
    Query(q): Query<RemoveSwarmWorkerQuery>,
) -> impl IntoResponse {
    match crate::missions::swarm::remove_worker(&rt, &swarm_id, &worker_id, q.force).await {
        Ok(worker) => (
            StatusCode::OK,
            Json(json!({
                "deleted": true,
                "removed": true,
                "worker_id": worker.id,
                "worker": worker,
            })),
        )
            .into_response(),
        Err(err) => {
            let msg = err.to_string();
            let status = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else if msg.contains("uncommitted") || msg.contains("force=true") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "error": msg }))).into_response()
        }
    }
}

pub(super) async fn post_swarm_message(
    State(rt): State<Arc<AgentRuntime>>,
    Path(swarm_id): Path<String>,
    Json(req): Json<PostSwarmMessageRequest>,
) -> impl IntoResponse {
    let sender = req.sender.as_deref().unwrap_or("user");
    let kind = req.kind.as_deref().unwrap_or("user_steer");
    match crate::missions::swarm::post_board_message(&rt, &swarm_id, sender, &req.content, kind).await {
        Ok(msg) => (StatusCode::OK, Json(json!(msg))).into_response(),
        Err(err) => {
            let msg = err.to_string();
            let status = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "error": msg }))).into_response()
        }
    }
}
