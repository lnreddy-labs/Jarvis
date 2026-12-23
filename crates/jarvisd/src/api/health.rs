use crate::runtime::AgentRuntime;
use axum::extract::State;
use axum::response::IntoResponse;
use axum::Json;
use jarvis_core::HealthResponse;
use std::sync::Arc;

pub(super) async fn health(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    let pending = rt.db.count_pending_approvals().unwrap_or(0);
    let resp = HealthResponse {
        status: "ok".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        default_provider: rt.providers.active_label(),
        loaded_agents: rt.list_agent_summaries().len(),
        pending_approvals: pending,
        uptime_secs: rt.started_at.elapsed().as_secs(),
    };
    Json(resp)
}

pub(super) async fn harness_status(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    Json(rt.harness_status().await)
}
