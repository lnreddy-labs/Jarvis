use crate::state::AgentRuntime;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use serde_json::json;
use std::sync::Arc;
use tracing::warn;

pub(super) async fn health(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    let version = env!("CARGO_PKG_VERSION");
    let default_provider = rt.providers.active_label();
    let loaded_agents = rt.list_agent_summaries().len();
    let uptime_secs = rt.started_at.elapsed().as_secs();

    match rt.db.count_pending_approvals() {
        Ok(pending) => {
            let secrets_healthy = rt.secrets.status_response(Vec::new()).backend_healthy;
            (
                StatusCode::OK,
                Json(json!({
                    "status": "ok",
                    "version": version,
                    "default_provider": default_provider,
                    "loaded_agents": loaded_agents,
                    "pending_approvals": pending,
                    "uptime_secs": uptime_secs,
                    "db_ok": true,
                    "secrets_healthy": secrets_healthy,
                })),
            )
        }
        Err(err) => {
            warn!(error = %err, "Health check failed DB probe");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "status": "degraded",
                    "version": version,
                    "default_provider": default_provider,
                    "loaded_agents": loaded_agents,
                    "pending_approvals": 0,
                    "uptime_secs": uptime_secs,
                    "db_ok": false,
                    "secrets_healthy": rt.secrets.is_vault_writable(),
                })),
            )
        }
    }
}

pub(super) async fn harness_status(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    Json(rt.harness_status().await)
}
