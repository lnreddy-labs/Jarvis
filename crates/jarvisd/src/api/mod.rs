mod activity;
mod attachments;
mod browser;
mod continuity;
mod health;
mod inbox;
mod memory;
mod missions;
pub mod relay;
mod settings;
mod skills;
mod threads;
mod workforce;
mod workspace;
mod ws;

#[cfg(test)]
mod tests;

use crate::state::AgentRuntime;
use anyhow::{anyhow, Result};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::{Json, Router};
use serde_json::json;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use tower_http::cors::{AllowOrigin, Any, CorsLayer};

/// Returns `true` if `bind_addr` resolves syntactically to a loopback interface
/// (`127.0.0.0/8`, `::1`, or `localhost`). Fails closed (`false`) for wildcards
/// (`0.0.0.0`, `::`), LAN IPs, hostnames, or malformed addresses.
pub fn is_loopback_bind_addr(bind_addr: &str) -> bool {
    let trimmed = bind_addr.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Ok(sock) = trimmed.parse::<SocketAddr>() {
        return sock.ip().is_loopback();
    }
    let host = if let Some(after_open) = trimmed.strip_prefix('[') {
        let Some((ipv6, trailing)) = after_open.split_once(']') else {
            return false;
        };
        if !trailing.is_empty() && !trailing.starts_with(':') {
            return false;
        }
        ipv6
    } else if let Some((h, _port)) = trimmed.rsplit_once(':') {
        h
    } else {
        trimmed
    };

    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

/// Startup bind-address guard (S-01): refuses binding `jarvisd` to any non-loopback
/// interface (e.g. `0.0.0.0:4789`, `[::]:4789`, LAN IP) unless a non-empty API token
/// (`JARVIS_API_TOKEN` / `security.api_token_env`) is configured.
pub fn validate_bind_auth_config(bind_addr: &str, api_token: Option<&str>) -> Result<()> {
    if is_loopback_bind_addr(bind_addr) {
        return Ok(());
    }
    let has_token = api_token
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some();
    if has_token {
        return Ok(());
    }
    Err(anyhow!(
        "refusing to bind jarvisd to non-loopback address `{bind_addr}` without a non-empty API token configured (set JARVIS_API_TOKEN or security.api_token_env)"
    ))
}

/// Constant-time byte-slice equality check without early-exit short-circuiting.
pub(super) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let len_diff = a.len() ^ b.len();
    let max_len = a.len().max(b.len());
    let mut diff: u8 = 0;
    for i in 0..max_len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0 && std::hint::black_box(len_diff) == 0
}

fn is_websocket_route(path: &str) -> bool {
    path == "/ws" || path.starts_with("/ws/")
}

/// Safe default CORS origin predicate when `security.allowed_origins` is empty:
/// permits only loopback (`localhost`, `127.0.0.0/8`, `[::1]`) over `http`/`https`
/// and Tauri desktop origins (`tauri://localhost`, `http(s)://tauri.localhost`).
fn is_default_safe_origin(origin: &str) -> bool {
    let trimmed = origin.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.eq_ignore_ascii_case("tauri://localhost")
        || trimmed.eq_ignore_ascii_case("https://tauri.localhost")
        || trimmed.eq_ignore_ascii_case("http://tauri.localhost")
    {
        return true;
    }

    let rest = if let Some(r) = trimmed.strip_prefix("http://") {
        r
    } else if let Some(r) = trimmed.strip_prefix("https://") {
        r
    } else {
        return false;
    };

    if rest.is_empty() || rest.contains(['/', '?', '#', '@']) {
        return false;
    }

    if let Some(after_open) = rest.strip_prefix('[') {
        let Some((ipv6, trailing)) = after_open.split_once(']') else {
            return false;
        };
        if !trailing.is_empty() {
            let Some(port_str) = trailing.strip_prefix(':') else {
                return false;
            };
            if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
        }
        return ipv6
            .parse::<Ipv6Addr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false);
    }

    let host = if let Some((h, port_str)) = rest.rsplit_once(':') {
        if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        h
    } else {
        rest
    };

    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<Ipv4Addr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
}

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
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if let Some(expected) = expected_token {
        let provided = extract_bearer_or_header(req.headers(), "x-jarvis-token").or_else(|| {
            if is_websocket_route(path) {
                extract_query_token(req.uri().query())
            } else {
                None
            }
        });
        let authorized = provided
            .as_deref()
            .map(|candidate| constant_time_eq(candidate.as_bytes(), expected.as_bytes()))
            .unwrap_or(false);
        if !authorized {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "unauthorized: valid Jarvis API token required" })),
            )
                .into_response();
        }
    }

    next.run(req).await
}

const REQUEST_ID_HEADER: &str = "x-request-id";

fn sanitize_request_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return None;
    }
    if trimmed
        .bytes()
        .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\')
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

async fn request_id_middleware(req: Request, next: Next) -> Response {
    let req_id = req
        .headers()
        .get(REQUEST_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(sanitize_request_id)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let span = tracing::info_span!(
        "http_request",
        request_id = %req_id,
        method = %method,
        path = %path
    );
    let mut resp = tracing::Instrument::instrument(next.run(req), span).await;
    if let Ok(val) = HeaderValue::from_str(&req_id) {
        resp.headers_mut().insert(
            axum::http::header::HeaderName::from_static(REQUEST_ID_HEADER),
            val,
        );
    }
    resp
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
            .allow_origin(AllowOrigin::predicate(|origin: &HeaderValue, _parts| {
                origin
                    .to_str()
                    .map(is_default_safe_origin)
                    .unwrap_or(false)
            }))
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
        // Native Copilot Agent Skills (discovery, live reload, live enable/disable)
        .route("/api/skills", get(skills::list_skills))
        .route("/api/skills/reload", post(skills::reload_skills))
        .route("/api/skills/:name/toggle", post(skills::toggle_skill))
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
            "/api/swarms/:id/workers/:worker_id",
            delete(missions::remove_swarm_worker),
        )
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
        .route("/api/kb/trash", get(memory::kb_list_trash))
        .route("/api/kb/restore", post(memory::kb_restore_page))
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
        .route(
            "/api/traces/:correlation_id",
            get(activity::get_trace_by_correlation),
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
            "/api/browser/isolation",
            post(browser::browser_set_isolation),
        )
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
        .merge(attachments::router())
        .merge(crate::voice::router())
        .layer(middleware::from_fn_with_state(
            Arc::clone(&runtime),
            api_auth_middleware,
        ))
        .layer(middleware::from_fn(request_id_middleware))
        .layer(cors)
        .with_state(runtime)
}

#[cfg(test)]
mod security_tests {
    use super::*;
    use crate::bus::EventBus;
    use crate::db::Database;
    use crate::harness::copilot::CopilotSdkHarness;
    use crate::mcp_store::McpStore;
    use crate::secrets::SecretStore;
    use crate::wiki::KnowledgeBase;
    use axum::body::Body;
    use axum::http::{header, Method, Request};
    use jarvis_core::JarvisConfig;
    use std::collections::HashMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::RwLock as StdRwLock;
    use tower::ServiceExt;
    use uuid::Uuid;

    fn build_security_test_router(api_token: Option<&str>) -> (Router, PathBuf) {
        let dir = std::env::temp_dir().join(format!("jarvis-api-sec-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let mut cfg = JarvisConfig::default();
        cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
        cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
        cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();
        cfg.providers.copilot.mock_mode = true;
        cfg.security.allowed_origins.clear();

        let db = Arc::new(Database::open(Path::new(&cfg.daemon.db_path)).unwrap());
        let mut env_map = HashMap::new();
        if let Some(tok) = api_token {
            env_map.insert(cfg.security.api_token_env.clone(), tok.to_string());
        }
        let secrets = Arc::new(SecretStore::new_with_key(
            Arc::clone(&db),
            [0x55u8; 32],
            true,
            dir.join(".env"),
            env_map,
        ));
        let bus = Arc::new(EventBus::with_redaction(Arc::clone(&db), 3, true));
        let mcp_store = Arc::new(
            McpStore::load_or_migrate(PathBuf::from(&cfg.daemon.mcp_config_path), &[])
                .unwrap()
                .with_secrets(Arc::clone(&secrets)),
        );
        let kb = Arc::new(KnowledgeBase::open(PathBuf::from(&cfg.daemon.knowledge_dir)).unwrap());
        let live_copilot = Arc::new(StdRwLock::new(cfg.providers.copilot.clone()));
        let harness: Arc<dyn crate::harness::AgentHarness> = Arc::new(CopilotSdkHarness::new(
            Arc::clone(&live_copilot),
            Arc::clone(&secrets),
        ));
        let rt = Arc::new(AgentRuntime::new_with_copilot_cfg(
            cfg,
            db,
            bus,
            harness,
            live_copilot,
            mcp_store,
            secrets,
            kb,
            Vec::new(),
        ));
        (build_router(rt), dir)
    }

    #[test]
    fn bind_auth_guard_refuses_non_loopback_without_token() {
        // Loopback addresses are allowed without a token
        assert!(validate_bind_auth_config("127.0.0.1:4789", None).is_ok());
        assert!(validate_bind_auth_config("127.0.1.1:4789", Some("")).is_ok());
        assert!(validate_bind_auth_config("[::1]:4789", None).is_ok());
        assert!(validate_bind_auth_config("localhost:4789", None).is_ok());

        // Non-loopback addresses MUST be refused when token is missing or blank
        for addr in [
            "0.0.0.0:4789",
            "[::]:4789",
            "192.168.1.42:4789",
            "10.0.0.5:4789",
            "jarvis.internal:4789",
            "",
        ] {
            assert!(
                validate_bind_auth_config(addr, None).is_err(),
                "expected refusal for `{addr}` with None token"
            );
            assert!(
                validate_bind_auth_config(addr, Some("")).is_err(),
                "expected refusal for `{addr}` with empty token"
            );
            assert!(
                validate_bind_auth_config(addr, Some("   ")).is_err(),
                "expected refusal for `{addr}` with whitespace token"
            );
        }

        // Non-loopback addresses succeed when a non-empty token is configured
        assert!(validate_bind_auth_config("0.0.0.0:4789", Some("secret-token")).is_ok());
        assert!(validate_bind_auth_config("[::]:4789", Some("secret-token")).is_ok());
        assert!(validate_bind_auth_config("192.168.1.42:4789", Some("secret-token")).is_ok());
    }

    #[test]
    fn constant_time_eq_compares_bytes_accurately() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"jarvis-secret-123", b"jarvis-secret-123"));
        assert!(!constant_time_eq(b"jarvis-secret-123", b"jarvis-secret-124"));
        assert!(!constant_time_eq(b"jarvis-secret-123", b"Xarvis-secret-123"));
        assert!(!constant_time_eq(b"jarvis-secret-123", b"jarvis-secret-12"));
        assert!(!constant_time_eq(b"jarvis-secret-123", b"jarvis-secret-1234"));
        assert!(!constant_time_eq(b"", b"a"));
    }

    #[tokio::test]
    async fn query_token_restricted_to_websocket_routes_only() {
        let (app, dir) = build_security_test_router(Some("s01-super-secret"));

        // 1. REST route with ?token= MUST be rejected with 401
        let rest_query = Request::builder()
            .method(Method::GET)
            .uri("/api/threads?token=s01-super-secret")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(rest_query).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // 2. REST route with spoofed Upgrade: websocket header + ?token= MUST still be rejected
        let rest_spoofed = Request::builder()
            .method(Method::GET)
            .uri("/api/threads?token=s01-super-secret")
            .header(header::UPGRADE, "websocket")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(rest_spoofed).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // 3. REST route with Authorization: Bearer header succeeds
        let rest_bearer = Request::builder()
            .method(Method::GET)
            .uri("/api/threads")
            .header(header::AUTHORIZATION, "Bearer s01-super-secret")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(rest_bearer).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 4. WebSocket routes reject wrong ?token= with 401, and accept valid ?token= past auth
        let ws_bad = Request::builder()
            .method(Method::GET)
            .uri("/ws?token=wrong-token")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(ws_bad).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        let ws_ok = Request::builder()
            .method(Method::GET)
            .uri("/ws?token=s01-super-secret")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(ws_ok).await.unwrap();
        assert_ne!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "/ws?token= with valid token must pass auth middleware"
        );

        let ws_browser_ok = Request::builder()
            .method(Method::GET)
            .uri("/ws/browser/tab-1?token=s01-super-secret")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(ws_browser_ok).await.unwrap();
        assert_ne!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "/ws/browser/:id?token= with valid token must pass auth middleware"
        );

        let ws_gemini_bad = Request::builder()
            .method(Method::GET)
            .uri("/ws/voice/realtime/gemini?token=wrong-token")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(ws_gemini_bad).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        let ws_gemini_ok = Request::builder()
            .method(Method::GET)
            .uri("/ws/voice/realtime/gemini?token=s01-super-secret")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(ws_gemini_ok).await.unwrap();
        assert_ne!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "/ws/voice/realtime/gemini?token= with valid token must pass auth middleware"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn default_cors_allows_loopback_and_tauri_and_blocks_external_origins() {
        let (app, dir) = build_security_test_router(None);

        for allowed in [
            "http://localhost:5173",
            "http://127.0.0.1:4789",
            "http://[::1]:1420",
            "tauri://localhost",
            "https://tauri.localhost",
        ] {
            let req = Request::builder()
                .method(Method::GET)
                .uri("/api/health")
                .header(header::ORIGIN, allowed)
                .body(Body::empty())
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let acao = resp
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|v| v.to_str().ok());
            assert_eq!(
                acao,
                Some(allowed),
                "expected default CORS to echo safe origin `{allowed}`"
            );
        }

        for blocked in [
            "https://evil.example.com",
            "http://localhost.evil.com",
            "http://127.0.0.1.evil.com",
            "http://192.168.1.50:5173",
            "null",
        ] {
            let req = Request::builder()
                .method(Method::GET)
                .uri("/api/health")
                .header(header::ORIGIN, blocked)
                .body(Body::empty())
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            let acao = resp
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|v| v.to_str().ok());
            assert_eq!(
                acao, None,
                "expected default CORS to block untrusted origin `{blocked}`, got {acao:?}"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
