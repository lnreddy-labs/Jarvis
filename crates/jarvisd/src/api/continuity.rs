use super::normalize_opt_string;
use crate::runtime::AgentRuntime;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use jarvis_core::{
    ContextZone, ContinuityPreviewRequest, ContinuityQuery, MemoryCategory, MemoryStatus,
    UpdateContinuityMemoryRequest, UpsertContinuityMemory,
};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

#[derive(Debug, Default, Deserialize)]
pub(super) struct ContinuityStateQuery {
    #[serde(default)]
    zone: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ContinuityMemoriesQuery {
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    zone: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ContinuityOpenLoopsQuery {
    #[serde(default)]
    zone: Option<String>,
    #[serde(default)]
    include_resolved: bool,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ResolveOpenLoopRequest {
    #[serde(default)]
    resolution_note: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ContinuityEntitiesQuery {
    #[serde(default)]
    zone: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct RunMaintenanceRequest {
    #[serde(default)]
    sync_wiki: Option<bool>,
}

fn parse_zone_opt(raw: Option<&str>) -> Option<ContextZone> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
        None
    } else {
        Some(ContextZone::from_str_loose(trimmed))
    }
}

fn parse_category_opt(raw: Option<&str>) -> Option<MemoryCategory> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
        None
    } else {
        Some(MemoryCategory::from_str_loose(trimmed))
    }
}

fn parse_status_opt(raw: Option<&str>) -> Option<MemoryStatus> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
        None
    } else {
        Some(MemoryStatus::from_str_loose(trimmed))
    }
}

pub(super) async fn get_state(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<ContinuityStateQuery>,
) -> impl IntoResponse {
    let zone = parse_zone_opt(q.zone.as_deref());
    let scope = normalize_opt_string(q.scope);
    match rt.continuity.get_continuity_brief(zone, scope.as_deref()).await {
        Ok(brief) => (StatusCode::OK, Json(json!(brief))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn list_memories(
    State(rt): State<Arc<AgentRuntime>>,
    Query(params): Query<ContinuityMemoriesQuery>,
) -> impl IntoResponse {
    let query = ContinuityQuery {
        query: normalize_opt_string(params.q),
        categories: parse_category_opt(params.category.as_deref())
            .into_iter()
            .collect(),
        zones: parse_zone_opt(params.zone.as_deref()).into_iter().collect(),
        scopes: normalize_opt_string(params.scope).into_iter().collect(),
        statuses: parse_status_opt(params.status.as_deref())
            .into_iter()
            .collect(),
        visibilities: Vec::new(),
        limit: params.limit.unwrap_or(50).clamp(1, 500),
    };

    match rt.continuity.list_memories(&query).await {
        Ok(memories) => (StatusCode::OK, Json(json!({ "memories": memories }))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn create_memory(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<UpsertContinuityMemory>,
) -> impl IntoResponse {
    if req.title.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "continuity memory title is required" })),
        )
            .into_response();
    }
    match rt.continuity.remember(req).await {
        Ok(memory) => (StatusCode::CREATED, Json(json!(memory))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn update_memory(
    State(rt): State<Arc<AgentRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<UpdateContinuityMemoryRequest>,
) -> impl IntoResponse {
    match rt.continuity.update_memory(&id, req).await {
        Ok(Some(memory)) => (StatusCode::OK, Json(json!(memory))).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("continuity memory `{id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn delete_memory(
    State(rt): State<Arc<AgentRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match rt.continuity.forget(&id).await {
        Ok(deleted) => (
            StatusCode::OK,
            Json(json!({ "deleted": deleted, "id": id })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn list_open_loops(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<ContinuityOpenLoopsQuery>,
) -> impl IntoResponse {
    let zone = parse_zone_opt(q.zone.as_deref());
    match rt.continuity.list_open_loops(zone, q.include_resolved).await {
        Ok(open_loops) => (
            StatusCode::OK,
            Json(json!({ "open_loops": open_loops })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn resolve_open_loop(
    State(rt): State<Arc<AgentRuntime>>,
    Path(id): Path<String>,
    body: Option<Json<ResolveOpenLoopRequest>>,
) -> impl IntoResponse {
    let note = body.and_then(|Json(req)| normalize_opt_string(req.resolution_note));
    match rt.continuity.resolve_open_loop(&id, note.as_deref()).await {
        Ok(Some(memory)) => (StatusCode::OK, Json(json!(memory))).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("continuity open loop `{id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn list_entities(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<ContinuityEntitiesQuery>,
) -> impl IntoResponse {
    let zone = parse_zone_opt(q.zone.as_deref());
    let kind = normalize_opt_string(q.kind).filter(|k| !k.eq_ignore_ascii_case("all"));
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    match rt
        .continuity
        .list_entities(zone, kind.as_deref(), limit)
        .await
    {
        Ok(entities) => (StatusCode::OK, Json(json!({ "entities": entities }))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn resolve_preview(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<ContinuityPreviewRequest>,
) -> impl IntoResponse {
    match rt.continuity.preview_resolution(req).await {
        Ok(preview) => (StatusCode::OK, Json(json!(preview))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn get_run_provenance(
    State(rt): State<Arc<AgentRuntime>>,
    Path(run_id): Path<String>,
) -> impl IntoResponse {
    match rt.continuity.list_run_provenance(&run_id).await {
        Ok(injections) => (
            StatusCode::OK,
            Json(json!({ "injections": injections })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn run_maintenance(
    State(rt): State<Arc<AgentRuntime>>,
    body: Option<Json<RunMaintenanceRequest>>,
) -> impl IntoResponse {
    let sync_wiki = body.and_then(|Json(req)| req.sync_wiki).unwrap_or(true);
    match rt.continuity.run_maintenance_tick(sync_wiki).await {
        Ok(report) => (StatusCode::OK, Json(json!(report))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}
