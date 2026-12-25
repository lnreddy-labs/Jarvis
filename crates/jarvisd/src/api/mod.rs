mod activity;
mod browser;
mod continuity;
mod health;
mod inbox;
mod memory;
mod missions;
pub mod relay;
mod settings;
mod threads;
mod workforce;
mod workspace;
mod ws;

#[cfg(test)]
mod tests;

use crate::runtime::AgentRuntime;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::{Json, Router};
use serde_json::json;
use std::sync::Arc;
use tower_http::cors::{AllowOrigin, Any, CorsLayer};

pub(crate) fn default_true_bool() -> bool {
    true
}

pub(crate) fn normalize_opt_string(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

pub(crate) fn extract_bearer_or_header(headers: &HeaderMap, alt_header: &str) -> Option<String> {
    if let Some(auth) = headers.get("authorization").and_then(|v| v.to_str().ok()) {
        let trimmed = auth.trim();
        if let Some(rest) = trimmed
            .strip_prefix("Bearer ")
            .or_else(|| trimmed.strip_prefix("bearer "))
        {
            let token = rest.trim();
            if !token.is_empty() {
                return Some(token.to_string());
            }
        }
    }
    headers
        .get(alt_header)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

fn extract_query_token(query: Option<&str>) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == "token" && !v.trim().is_empty() {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

async fn api_auth_middleware(
    State(rt): State<Arc<AgentRuntime>>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    // Always allow health checks and CORS preflights; `/api/inbox/*` enforces its own secret check;
    // `/api/relay/approvals/*` & `/api/relay/telegram/webhook` enforce HMAC + single-use DB nonces.
    if req.method() == axum::http::Method::OPTIONS
        || path == "/api/health"
        || path.starts_with("/api/inbox/")
        || path.starts_with("/api/relay/approvals/")
        || path == "/api/relay/telegram/webhook"
    {
        return next.run(req).await;
    }

    let expected_token = rt
        .secrets
        .get(&rt.cfg.security.api_token_env)
        .filter(|s| !s.trim().is_empty());

    if let Some(expected) = expected_token {
        let provided = extract_bearer_or_header(req.headers(), "x-jarvis-token")
            .or_else(|| extract_query_token(req.uri().query()));
        if provided.as_deref() != Some(expected.as_str()) {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "unauthorized: valid Jarvis API token required" })),
            )
                .into_response();
        }
    }

    next.run(req).await
}

pub fn build_router(runtime: Arc<AgentRuntime>) -> Router {
    let parsed_origins: Vec<HeaderValue> = runtime
        .cfg
        .security
        .allowed_origins
        .iter()
        .filter_map(|o| HeaderValue::from_str(o.trim()).ok())
        .collect();
    let cors = if parsed_origins.is_empty() {
        CorsLayer::new()
            .allow_origin(Any)
            .allow_methods(Any)
            .allow_headers(Any)
    } else {
        CorsLayer::new()
            .allow_origin(AllowOrigin::list(parsed_origins))
            .allow_methods(Any)
            .allow_headers(Any)
    };

    Router::new()
        // Health & Harness
        .route("/api/health", get(health::health))
        .route("/api/harness/status", get(health::harness_status))
        // Settings, Providers, Secrets, MCP, Standing Rules
        .route(
            "/api/settings",
            get(settings::get_settings).patch(settings::update_settings),
        )
        .route("/api/secrets", get(settings::list_secrets))
        .route(
            "/api/secrets/import-dotenv",
            post(settings::import_dotenv_secrets),
        )
        .route(
            "/api/secrets/:name",
            put(settings::upsert_secret).delete(settings::delete_secret),
        )
        .route(
            "/api/copilot/auth-status",
            get(settings::check_copilot_auth_status).post(settings::check_copilot_auth_status),
        )
        .route("/api/providers", get(settings::list_providers))
        .route("/api/providers/select", post(settings::select_provider))
        .route("/api/integrations", get(settings::list_integrations))
        .route(
            "/api/mcp",
            get(settings::list_integrations).post(settings::create_mcp_integration),
        )
        .route(
            "/api/mcp/config",
            get(settings::get_mcp_config).put(settings::save_mcp_config),
        )
        .route(
            "/api/mcp/:id",
            patch(settings::toggle_mcp_integration)
                .put(settings::update_mcp_integration)
                .delete(settings::delete_mcp_integration),
        )
        .route("/api/mcp/:id/check", post(settings::check_mcp_integration))
        .route(
            "/api/rules",
            get(settings::list_rules).post(settings::create_rule),
        )
        .route(
            "/api/rules/:id",
            patch(settings::update_rule).delete(settings::delete_rule),
        )
        // Workforce: Agents, Guided Specialists, Automations
        .route("/api/agents", get(workforce::list_agents))
        .route("/api/agents/generate", post(workforce::generate_agent))
        .route(
            "/api/agents/:id",
            put(workforce::save_agent).delete(workforce::delete_agent),
        )
        .route("/api/agents/:id/raw", get(workforce::get_agent_raw))
        .route("/api/agents/:id/trigger", post(workforce::trigger_agent))
        .route(
            "/api/agents/:id/autonomy",
            patch(workforce::update_agent_autonomy),
        )
        .route(
            "/api/workforce/templates",
            get(workforce::list_workforce_templates),
        )
        .route(
            "/api/workforce/specialists/draft",
            post(workforce::draft_specialist),
        )
        .route(
            "/api/workforce/specialists/:id/dry-run",
            post(workforce::dry_run_specialist),
        )
        .route(
            "/api/workforce/specialists/:id/activate",
            post(workforce::activate_specialist),
        )
        .route(
            "/api/automations",
            get(workforce::list_automations).post(workforce::create_automation),
        )
        .route(
            "/api/automations/:id",
            get(workforce::get_automation)
                .put(workforce::update_automation)
                .delete(workforce::delete_automation),
        )
        .route(
            "/api/automations/:id/toggle",
            patch(workforce::toggle_automation),
        )
        .route(
            "/api/automations/:id/archive",
            post(workforce::archive_automation),
        )
        .route(
            "/api/automations/:id/events",
            get(activity::list_automation_events),
        )
        // Threads & Chat
        .route(
            "/api/threads",
            get(threads::list_threads).post(threads::create_thread),
        )
        .route(
            "/api/threads/main",
            get(threads::get_or_create_main_stream).post(threads::get_or_create_main_stream),
        )
        .route(
            "/api/threads/:id",
            patch(threads::update_thread).delete(threads::delete_thread),
        )
        .route(
            "/api/threads/:id/messages",
            get(threads::list_messages).post(threads::post_message),
        )
        .route("/api/threads/:id/usage", get(threads::get_thread_usage))
        .route("/api/threads/:id/cancel", post(threads::cancel_thread_runs))
        .route(
            "/api/threads/:id/promote-mission",
            post(threads::promote_thread_to_mission),
        )
        // Missions, Deliverables & Swarms
        .route(
            "/api/missions",
            get(missions::list_missions).post(missions::create_mission),
        )
        .route(
            "/api/missions/:id",
            get(missions::get_mission)
                .patch(missions::update_mission)
                .delete(missions::delete_mission),
        )
        .route("/api/missions/:id/resume", post(missions::resume_mission))
        .route("/api/missions/:id/cancel", post(missions::cancel_mission))
        .route("/api/missions/:id/fail", post(missions::fail_mission))
        .route("/api/missions/:id/complete", post(missions::complete_mission))
        .route(
            "/api/missions/:id/budget",
            patch(missions::update_mission_budget),
        )
        .route("/api/missions/:id/events", get(missions::list_mission_events))
        .route(
            "/api/missions/:id/deliverables",
            get(missions::list_mission_deliverables).post(missions::create_mission_deliverable),
        )
        .route(
            "/api/missions/:id/deliverables/:deliverable_id",
            patch(missions::update_mission_deliverable)
                .delete(missions::delete_mission_deliverable),
        )
        .route("/api/deliverables", get(missions::list_deliverables))
        .route(
            "/api/deliverables/:id",
            delete(missions::delete_deliverable_by_id),
        )
        .route(
            "/api/deliverables/:id/save-to-wiki",
            post(missions::save_deliverable_to_wiki),
        )
        .route(
            "/api/swarms",
            get(missions::list_swarms).post(missions::create_swarm),
        )
        .route(
            "/api/swarms/:id",
            get(missions::get_swarm)
                .patch(missions::update_swarm_status)
                .delete(missions::delete_swarm),
        )
        .route("/api/swarms/:id/stop", post(missions::stop_swarm))
        .route("/api/swarms/:id/workers", post(missions::add_swarm_worker))
        .route(
            "/api/swarms/:id/workers/:worker_id/stop",
            post(missions::stop_swarm_worker),
        )
        .route(
            "/api/swarms/:id/workers/:worker_id/retry",
            post(missions::retry_swarm_worker),
        )
        .route(
            "/api/swarms/:id/workers/:worker_id/diff",
            get(missions::get_swarm_worker_diff),
        )
        .route(
            "/api/swarms/:id/workers/:worker_id/merge",
            post(missions::merge_swarm_worker_worktree),
        )
        .route(
            "/api/swarms/:id/workers/:worker_id/model",
            patch(missions::update_swarm_worker_model),
        )
        .route(
            "/api/swarms/:id/messages",
            post(missions::post_swarm_message),
        )
        // Memory & Knowledge Base
        .route(
            "/api/memory",
            get(memory::list_memory).post(memory::save_memory),
        )
        .route("/api/memory/search", post(memory::search_memory))
        .route("/api/memory/:id", delete(memory::delete_memory))
        .route("/api/kb/overview", get(memory::kb_overview))
        .route(
            "/api/kb/page",
            get(memory::kb_read_page)
                .put(memory::kb_write_page)
                .delete(memory::kb_delete_page),
        )
        .route("/api/kb/raw", post(memory::kb_ingest_raw))
        .route("/api/kb/search", post(memory::kb_search))
        .route("/api/kb/lint", post(memory::kb_lint))
        .route("/api/kb/query", post(memory::kb_query))
        .route("/api/kb/rebuild-index", post(memory::kb_rebuild_index))
        .route("/api/kb/capture", post(memory::capture_to_wiki))
        .route("/api/kb/librarian/run", post(memory::kb_run_librarian))
        // Continuity Engine
        .route("/api/continuity/state", get(continuity::get_state))
        .route(
            "/api/continuity/memories",
            get(continuity::list_memories).post(continuity::create_memory),
        )
        .route(
            "/api/continuity/memories/:id",
            patch(continuity::update_memory).delete(continuity::delete_memory),
        )
        .route("/api/continuity/open-loops", get(continuity::list_open_loops))
        .route(
            "/api/continuity/open-loops/:id/resolve",
            post(continuity::resolve_open_loop),
        )
        .route("/api/continuity/entities", get(continuity::list_entities))
        .route(
            "/api/continuity/resolve-preview",
            post(continuity::resolve_preview),
        )
        .route(
            "/api/continuity/runs/:run_id/provenance",
            get(continuity::get_run_provenance),
        )
        .route(
            "/api/continuity/maintenance",
            post(continuity::run_maintenance),
        )
        // Activity, Today, Tasks, Approvals, Clarifications, Usage, Traces, Runs, Events
        .route("/api/today", get(activity::get_today_briefing))
        .route("/api/today/briefing", post(activity::generate_today_briefing))
        .route(
            "/api/tasks",
            get(activity::list_tasks).post(activity::create_tasks),
        )
        .route(
            "/api/tasks/:id",
            patch(activity::update_task).delete(activity::delete_task),
        )
        .route("/api/approvals", get(activity::list_approvals))
        .route("/api/approvals/:id/decide", post(activity::decide_approval))
        // Phase 3B: Interactive Remote Approval Relays
        .route(
            "/api/relay/approvals/:token",
            get(relay::get_approval_confirmation_page),
        )
        .route(
            "/api/relay/approvals/:token/confirm",
            post(relay::confirm_approval_relay),
        )
        .route("/api/relay/telegram/webhook", post(relay::telegram_webhook))
        .route("/api/relay/test", post(relay::test_relay))
        .route("/api/clarifications", get(activity::list_clarifications))
        .route(
            "/api/clarifications/:id/answer",
            post(activity::answer_clarification),
        )
        .route("/api/traces", get(activity::list_traces))
        .route(
            "/api/traces/cleanup",
            post(activity::cleanup_orphaned_traces),
        )
        .route("/api/a2a/tasks", get(activity::list_a2a_tasks))
        .route("/api/a2a/agents", get(activity::list_a2a_agents))
        .route("/api/metrics", get(activity::get_metrics))
        .route("/api/usage", get(activity::get_global_usage))
        .route("/api/usage/summary", get(activity::get_global_usage))
        .route("/api/usage/quota", get(activity::get_usage_quota))
        .route("/api/events", get(activity::list_events))
        .route("/api/events/recipes", get(activity::get_event_recipes))
        .route("/api/events/test", post(activity::publish_test_event))
        .route("/api/runs", get(activity::list_runs))
        .route("/api/runs/:id/replay", post(activity::replay_run))
        .route("/api/runs/:id/cancel", post(activity::cancel_run))
        .route(
            "/api/runs/:id/audit-bundle",
            get(activity::get_run_audit_bundle),
        )
        .route("/api/subagents", get(activity::list_subagents))
        .route("/api/subagents/:id", get(activity::get_subagent))
        // Inbox & External Threads
        .route("/api/inbox/:source", post(inbox::ingest_inbox_event))
        .route("/api/external-threads", get(inbox::list_external_threads))
        // Workspace Explorer & Git Diff
        .route("/api/workspace/tree", get(workspace::workspace_tree))
        .route("/api/workspace/file", get(workspace::workspace_file))
        .route("/api/workspace/image", get(workspace::workspace_image))
        .route("/api/workspace/diff", get(workspace::workspace_diff))
        .route(
            "/api/workspace/pick-folder",
            post(workspace::workspace_pick_folder),
        )
        // Embedded Browser & CDP WebSocket
        .route("/api/browser/status", get(browser::browser_status))
        .route("/api/browser/start", post(browser::browser_start))
        .route("/api/browser/stop", post(browser::browser_stop))
        .route("/api/browser/takeover", post(browser::browser_takeover))
        .route("/api/browser/handback", post(browser::browser_handback))
        .route("/api/browser/popout", post(browser::browser_popout))
        .route(
            "/api/browser/tabs",
            get(browser::browser_tabs).post(browser::browser_new_tab),
        )
        .route(
            "/api/browser/tabs/:id/activate",
            post(browser::browser_activate_tab),
        )
        .route(
            "/api/browser/tabs/:id/owner",
            post(browser::browser_set_tab_owner),
        )
        .route("/api/browser/tabs/:id", delete(browser::browser_close_tab))
        .route("/ws/browser/:id", get(browser::ws_browser_handler))
        // Live EventBus WebSocket
        .route("/ws", get(ws::ws_handler))
        .merge(crate::attachments::router())
        .merge(crate::voice::router())
        .layer(middleware::from_fn_with_state(
            Arc::clone(&runtime),
            api_auth_middleware,
        ))
        .layer(cors)
        .with_state(runtime)
}
