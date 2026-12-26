use super::{constant_time_eq, extract_bearer_or_header};
use crate::state::AgentRuntime;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InboxSecretVerification {
    Verified,
    NotConfigured,
    Unauthorized,
}

fn verify_inbox_secret(rt: &AgentRuntime, headers: &HeaderMap) -> InboxSecretVerification {
    let expected_inbox = rt
        .secrets
        .get(&rt.cfg.security.inbox_secret_env)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let expected_api = rt
        .secrets
        .get(&rt.cfg.security.api_token_env)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if expected_inbox.is_none() && expected_api.is_none() {
        return InboxSecretVerification::NotConfigured;
    }

    let provided = extract_bearer_or_header(headers, "x-jarvis-inbox-secret")
        .or_else(|| extract_bearer_or_header(headers, "x-jarvis-token"));
    let Some(tok) = provided.as_deref() else {
        return InboxSecretVerification::Unauthorized;
    };

    let inbox_match = expected_inbox
        .as_deref()
        .is_some_and(|exp| constant_time_eq(tok.as_bytes(), exp.as_bytes()));
    let api_match = expected_api
        .as_deref()
        .is_some_and(|exp| constant_time_eq(tok.as_bytes(), exp.as_bytes()));

    if inbox_match || api_match {
        InboxSecretVerification::Verified
    } else {
        InboxSecretVerification::Unauthorized
    }
}

pub(super) async fn ingest_inbox_event(
    State(rt): State<Arc<AgentRuntime>>,
    Path(source): Path<String>,
    headers: HeaderMap,
    Json(mut req): Json<InboxEventRequest>,
) -> impl IntoResponse {
    let auth = verify_inbox_secret(&rt, &headers);
    match auth {
        InboxSecretVerification::Unauthorized => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "unauthorized: valid inbox secret or API token required" })),
            )
                .into_response();
        }
        InboxSecretVerification::NotConfigured if req.approval_decision.is_some() => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "error": "forbidden: approval_decision via inbox requires a configured inbox secret or API token"
                })),
            )
                .into_response();
        }
        InboxSecretVerification::Verified | InboxSecretVerification::NotConfigured => {}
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
