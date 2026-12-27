use crate::state::AgentRuntime;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

#[derive(Debug, Default, Deserialize)]
pub(super) struct SkillsQuery {
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ReloadSkillsRequest {
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ToggleSkillRequest {
    pub enabled: bool,
    #[serde(default)]
    pub session_id: Option<String>,
}

/// `GET /api/skills` — returns configured skill directories, discovered `SKILL.md` catalog,
/// and (when a live session exists) the runtime skill list from the Copilot SDK.
pub(super) async fn list_skills(
    State(rt): State<Arc<AgentRuntime>>,
    Query(query): Query<SkillsQuery>,
) -> impl IntoResponse {
    let directories = rt.resolved_skill_directories();
    let discovered = rt.discover_local_skills();
    let live = rt
        .harness
        .list_session_skills(query.session_id.as_deref())
        .await
        .ok();

    Json(json!({
        "directories": directories,
        "skills": discovered.skills,
        "warnings": discovered.warnings,
        "errors": discovered.errors,
        "live": live,
    }))
}

/// `POST /api/skills/reload` — reloads skill definitions across all active Copilot SDK sessions
/// (or a single `session_id`) without restarting Jarvis.
pub(super) async fn reload_skills(
    State(rt): State<Arc<AgentRuntime>>,
    body: Option<Json<ReloadSkillsRequest>>,
) -> impl IntoResponse {
    let session_id = body.and_then(|b| b.0.session_id);
    let live_reload = match rt.harness.reload_skills(session_id.as_deref()).await {
        Ok(val) => val,
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };
    let discovered = rt.discover_local_skills();
    Json(json!({
        "reloaded": true,
        "directories": rt.resolved_skill_directories(),
        "skills": discovered.skills,
        "discovery_warnings": discovered.warnings,
        "discovery_errors": discovered.errors,
        "live": live_reload,
    }))
    .into_response()
}

/// `POST /api/skills/{name}/toggle` — enables or disables a skill across live sessions and
/// future turns without restarting Jarvis.
pub(super) async fn toggle_skill(
    State(rt): State<Arc<AgentRuntime>>,
    Path(name): Path<String>,
    Json(req): Json<ToggleSkillRequest>,
) -> impl IntoResponse {
    let skill_name = name.trim().to_string();
    if skill_name.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "skill name must not be empty" })),
        )
            .into_response();
    }

    if req.session_id.is_none() {
        rt.set_skill_enabled_locally(&skill_name, req.enabled);
    }

    let live = match rt
        .harness
        .toggle_skill(&skill_name, req.enabled, req.session_id.as_deref())
        .await
    {
        Ok(val) => val,
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    Json(json!({
        "name": skill_name,
        "enabled": req.enabled,
        "live": live,
    }))
    .into_response()
}
