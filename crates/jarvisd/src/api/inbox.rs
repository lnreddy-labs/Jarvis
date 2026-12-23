use super::extract_bearer_or_header;
use crate::runtime::AgentRuntime;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use jarvis_core::InboxEventRequest;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

#[derive(Debug, Deserialize)]
pub(super) struct ExternalThreadsQuery {
    #[serde(default = "default_external_threads_limit")]
    limit: usize,
}

fn default_external_threads_limit() -> usize {
    50
}

pub(super) async fn ingest_inbox_event(
    State(rt): State<Arc<AgentRuntime>>,
    Path(source): Path<String>,
    headers: HeaderMap,
    Json(mut req): Json<InboxEventRequest>,
) -> impl IntoResponse {
    let expected_inbox = rt
        .secrets
        .get(&rt.cfg.security.inbox_secret_env)
        .filter(|s| !s.trim().is_empty());
    let expected_api = rt
        .secrets
        .get(&rt.cfg.security.api_token_env)
        .filter(|s| !s.trim().is_empty());

    if expected_inbox.is_some() || expected_api.is_some() {
        let provided = extract_bearer_or_header(&headers, "x-jarvis-inbox-secret")
            .or_else(|| extract_bearer_or_header(&headers, "x-jarvis-token"));
        let authorized = match provided.as_deref() {
            Some(tok) => {
                expected_inbox.as_deref() == Some(tok) || expected_api.as_deref() == Some(tok)
            }
            None => false,
        };
        if !authorized {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "unauthorized: valid inbox secret or API token required" })),
            )
                .into_response();
        }
    }

    // Forward explicit idempotency / webhook delivery headers into `req.idempotency_key` if unset.
    if req
        .idempotency_key
        .as_deref()
        .map(str::trim)
        .is_none_or(str::is_empty)
    {
        for header_name in [
            "idempotency-key",
            "x-github-delivery",
            "x-webhook-id",
            "x-request-id",
        ] {
            if let Some(val) = headers
                .get(header_name)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                req.idempotency_key = Some(if header_name == "idempotency-key" {
                    val.to_string()
                } else {
                    format!("inbox:{source}:{val}")
                });
                break;
            }
        }
    }

    match rt.ingest_inbox_event(&source, req).await {
        Ok(resp) => (StatusCode::ACCEPTED, Json(resp)).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn list_external_threads(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<ExternalThreadsQuery>,
) -> impl IntoResponse {
    let limit = q.limit.clamp(1, 500);
    match rt.db.list_external_threads(limit) {
        Ok(items) => (StatusCode::OK, Json(items)).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}
