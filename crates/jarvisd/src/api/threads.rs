use crate::db::threads::is_main_stream_thread_id;
use crate::db::CreateThreadOptions;
use crate::missions::MissionService;
use crate::runtime::AgentRuntime;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use jarvis_core::{
    CreateMessageRequest, PromoteThreadToMissionRequest, ThreadRecord, UpdateThreadRequest,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

fn thread_to_json(thread: &ThreadRecord) -> Value {
    let mut val = serde_json::to_value(thread).unwrap_or_else(|_| json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert(
            "is_main_stream".to_string(),
            Value::Bool(is_main_stream_thread_id(&thread.id)),
        );
    }
    val
}

#[derive(Debug, Deserialize)]
pub(super) struct CreateThreadRequest {
    agent_id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    harness: Option<String>,
    #[serde(default)]
    working_directory: Option<String>,
    #[serde(default)]
    permission_mode: Option<String>,
    #[serde(default)]
    agent_mode: Option<String>,
    #[serde(default)]
    enabled_mcp_servers: Option<Vec<String>>,
    #[serde(default)]
    model: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct CancelThreadRequest {
    #[serde(default)]
    reason: Option<String>,
}

pub(super) async fn list_threads(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match rt.db.list_threads() {
        Ok(threads) => {
            let payload: Vec<Value> = threads.iter().map(thread_to_json).collect();
            (StatusCode::OK, Json(Value::Array(payload))).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn get_or_create_main_stream(
    State(rt): State<Arc<AgentRuntime>>,
) -> impl IntoResponse {
    let default_mcp = rt
        .get_agent("jarvis")
        .ok()
        .filter(|a| !a.meta.mcp_servers.is_empty())
        .map(|a| a.meta.mcp_servers)
        .unwrap_or_else(|| rt.default_chat_mcp_names());
    let default_dir = rt.current_default_working_directory();

    match rt
        .db
        .get_or_create_main_stream_thread(Some(&default_dir), &default_mcp)
    {
        Ok(thread) => (StatusCode::OK, Json(thread_to_json(&thread))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn create_thread(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<CreateThreadRequest>,
) -> impl IntoResponse {
    let agent_id = req.agent_id.trim();
    if agent_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "agent_id is required" })),
        )
            .into_response();
    }

    let title = req
        .title
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| {
            if agent_id == "jarvis" {
                "New thread".to_string()
            } else {
                rt.get_agent(agent_id)
                    .map(|a| a.meta.name)
                    .unwrap_or_else(|_| "New thread".to_string())
            }
        });

    let opts = CreateThreadOptions {
        harness: req.harness,
        working_directory: req.working_directory,
        permission_mode: req.permission_mode,
        agent_mode: req.agent_mode,
        enabled_mcp_servers: req.enabled_mcp_servers,
        model: req.model,
    };
    let default_mcp = rt
        .get_agent(agent_id)
        .ok()
        .filter(|a| !a.meta.mcp_servers.is_empty())
        .map(|a| a.meta.mcp_servers)
        .unwrap_or_else(|| rt.default_chat_mcp_names());

    let default_dir = rt.current_default_working_directory();
    match rt.db.create_thread_with_options(
        agent_id,
        &title,
        opts,
        Some(&default_dir),
        &default_mcp,
    ) {
        Ok(thread) => (StatusCode::OK, Json(thread_to_json(&thread))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn update_thread(
    State(rt): State<Arc<AgentRuntime>>,
    Path(thread_id): Path<String>,
    Json(req): Json<UpdateThreadRequest>,
) -> impl IntoResponse {
    let mode_changed = req.permission_mode.is_some() || req.agent_mode.is_some();
    match rt.db.update_thread(&thread_id, &req) {
        Ok(Some(thread)) => {
            if mode_changed {
                if let Some(session_id) = thread.harness_session_id.as_deref() {
                    let _ = rt
                        .harness
                        .configure_session(
                            session_id,
                            Some(&thread.permission_mode),
                            Some(&thread.agent_mode),
                        )
                        .await;
                }
            }
            (StatusCode::OK, Json(thread_to_json(&thread))).into_response()
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("thread `{thread_id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn delete_thread(
    State(rt): State<Arc<AgentRuntime>>,
    Path(thread_id): Path<String>,
) -> impl IntoResponse {
    if is_main_stream_thread_id(&thread_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "deleted": false,
                "id": thread_id,
                "error": "The Jarvis Main Stream thread is permanent and cannot be deleted.",
            })),
        )
            .into_response();
    }

    match rt.delete_thread(&thread_id).await {
        Ok(Some(_)) => (
            StatusCode::OK,
            Json(json!({ "deleted": true, "id": thread_id })),
        )
            .into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "deleted": false,
                "id": thread_id,
                "error": format!("thread `{thread_id}` not found"),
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

pub(super) async fn list_messages(
    State(rt): State<Arc<AgentRuntime>>,
    Path(thread_id): Path<String>,
) -> impl IntoResponse {
    match rt.db.list_messages(&thread_id, 200) {
        Ok(msgs) => (StatusCode::OK, Json(json!(msgs))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn get_thread_usage(
    State(rt): State<Arc<AgentRuntime>>,
    Path(thread_id): Path<String>,
) -> impl IntoResponse {
    match rt.db.get_thread_usage(&thread_id) {
        Ok(usage) => (StatusCode::OK, Json(json!(usage))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn post_message(
    State(rt): State<Arc<AgentRuntime>>,
    Path(thread_id): Path<String>,
    Json(req): Json<CreateMessageRequest>,
) -> impl IntoResponse {
    match rt
        .handle_user_reply_with_target(
            &thread_id,
            &req.content,
            req.dry_run,
            req.attachments,
            req.target_agent_id,
        )
        .await
    {
        Ok(run) => (StatusCode::OK, Json(json!(run))).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn cancel_thread_runs(
    State(rt): State<Arc<AgentRuntime>>,
    Path(thread_id): Path<String>,
    body: Option<Json<CancelThreadRequest>>,
) -> impl IntoResponse {
    let reason = body.and_then(|Json(r)| r.reason);
    let canceled_run_ids = rt.cancel_thread_runs(&thread_id, reason);
    (
        StatusCode::OK,
        Json(json!({
            "thread_id": thread_id,
            "status": "canceled",
            "canceled_run_ids": canceled_run_ids,
            "canceled_task_ids": [],
        })),
    )
}

pub(super) async fn promote_thread_to_mission(
    State(rt): State<Arc<AgentRuntime>>,
    Path(thread_id): Path<String>,
    body: Option<Json<PromoteThreadToMissionRequest>>,
) -> impl IntoResponse {
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let svc = MissionService::new(Arc::clone(&rt));
    match svc.promote_thread(&thread_id, req).await {
        Ok(resp) => (StatusCode::CREATED, Json(json!(resp))).into_response(),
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
