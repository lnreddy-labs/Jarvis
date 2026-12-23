use crate::db::{parse_task_timestamp, CreateThreadOptions, TaskQueryFilter};
use crate::harness::HarnessAuthStatus;
use crate::mcp_store::probe_mcp_server_with_secrets;
use crate::providers::copilot_sidecar::CopilotSidecarProvider;
use crate::providers::ChatMessage;
use crate::runtime::AgentRuntime;
use crate::scheduler::{event_topic_matches, validate_triggers};
use crate::secrets::{
    collect_configured_secret_names, default_description_for_key, infer_scope_for_key,
    normalize_scope, validate_secret_name, KnownSecretSlot,
};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use jarvis_core::config::{
    default_voice_azure_api_key_env, default_voice_azure_api_version,
    default_voice_custom_api_key_env, default_voice_custom_label,
    default_voice_custom_stt_model, default_voice_gemini_api_key_env,
    default_voice_gemini_base_url, default_voice_gemini_stt_model,
    default_voice_openai_api_key_env, default_voice_openai_base_url,
    default_voice_openai_stt_model, CopilotByokConfig, GuardrailsConfig, McpServerConfig,
    MemoryConfig, NotificationsConfig, SchedulerConfig,
};
use jarvis_core::{
    AddSwarmWorkerRequest, AgentDefinition, AgentFrontmatter, AgentPermissions,
    ApprovalDecisionRequest, ApprovalStatus, ArchiveAutomationRequest, BusEvent,
    CaptureToWikiRequest, CaptureToWikiResponse, CorrelationContext, CreateMessageRequest,
    CreateSwarmRequest, CreateTasksRequest, EventKind, EventRecipesResponse, HealthResponse,
    InboxEventRequest, MergeSwarmWorktreeRequest, PostSwarmMessageRequest, RetrySwarmWorkerRequest,
    RunRecord, RunStatus, StopSwarmRequest, TestEventRequest, TestEventResponse,
    TodayAutomationRunItem, TodayBriefingDigest,
    TodayBriefingResponse, TodayUpcomingItem, TodayWikiPulseItem, ToggleAutomationRequest,
    TriggerAgentRequest, TriggerSpec, UpdateSwarmStatusRequest, UpdateSwarmWorkerModelRequest,
    UpdateTaskRequest, UpdateThreadRequest, UpsertAutomationRequest, WebhookRecipeItem,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use tower_http::cors::{AllowOrigin, Any, CorsLayer};

#[derive(Debug, Deserialize)]
struct ApprovalQuery {
    #[serde(default)]
    pending_only: bool,
}

#[derive(Debug, Deserialize)]
struct SubagentsQuery {
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default = "default_subagent_limit")]
    limit: usize,
}

fn default_subagent_limit() -> usize {
    120
}

#[derive(Debug, Deserialize)]
struct ProvidersQuery {
    #[serde(default)]
    refresh: bool,
}

#[derive(Debug, Deserialize)]
struct SelectProviderRequest {
    provider: String,
    #[serde(default)]
    model: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SaveAgentRequest {
    raw: String,
}

#[derive(Debug, Deserialize)]
struct GenerateAgentRequest {
    description: String,
}

#[derive(Debug, Deserialize)]
struct CreateThreadRequest {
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

#[derive(Debug, Deserialize)]
struct AnswerClarificationRequest {
    #[serde(default)]
    answer: Option<String>,
    #[serde(default)]
    remember: bool,
    #[serde(default)]
    dismissed: bool,
}

#[derive(Debug, Deserialize)]
struct ToggleMcpRequest {
    enabled: bool,
}

#[derive(Debug, Deserialize)]
struct UpsertMcpServerRequest {
    name: String,
    #[serde(rename = "type", default)]
    transport_type: Option<String>,
    #[serde(default)]
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    headers: HashMap<String, String>,
    #[serde(default)]
    env: HashMap<String, String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    tools: Vec<String>,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default = "default_true_bool")]
    enabled: bool,
}

fn default_true_bool() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct SaveMcpConfigRequest {
    raw: String,
}

#[derive(Debug, Deserialize)]
struct KbPageQuery {
    path: String,
}

#[derive(Debug, Deserialize)]
struct SaveKbPageRequest {
    path: String,
    content: String,
    #[serde(default)]
    log_note: Option<String>,
}

#[derive(Debug, Deserialize)]
struct IngestKbRawRequest {
    title: String,
    #[serde(default)]
    source: Option<String>,
    content: String,
    #[serde(default)]
    compile_with_jarvis: bool,
}

#[derive(Debug, Deserialize)]
struct SearchKbRequest {
    query: String,
    #[serde(default = "default_kb_search_limit")]
    limit: usize,
}

fn default_kb_search_limit() -> usize {
    20
}

#[derive(Debug, Default, Deserialize)]
struct LintKbRequest {
    #[serde(default)]
    fix_with_jarvis: bool,
}

#[derive(Debug, Deserialize)]
struct QueryKbRequest {
    question: String,
    #[serde(default)]
    file_back: bool,
}

#[derive(Debug, Default, Deserialize)]
struct ReplayRunRequest {
    #[serde(default = "default_true_bool")]
    dry_run: bool,
}

#[derive(Debug, Deserialize)]
struct SaveMemoryRequest {
    #[serde(default = "default_memory_scope")]
    scope: String,
    key: String,
    value: String,
}

fn default_memory_scope() -> String {
    "global".to_string()
}

#[derive(Debug, Deserialize)]
struct SearchMemoryRequest {
    query: String,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default = "default_search_limit")]
    limit: usize,
}

fn default_search_limit() -> usize {
    8
}

#[derive(Debug, Default, Deserialize)]
struct CancelRunRequest {
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Serialize)]
struct CorrelationTrace {
    correlation_id: String,
    title: String,
    agent_id: String,
    agent_name: String,
    status: String,
    has_runs: bool,
    dry_run: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<jarvis_core::UsageSummary>,
    started_at: String,
    max_hop: u8,
    run_count: usize,
    runs: Vec<RunRecord>,
    events: Vec<BusEvent>,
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
        .route("/api/health", get(health))
        .route("/api/settings", get(get_settings).patch(update_settings))
        .route("/api/secrets", get(list_secrets))
        .route("/api/secrets/import-dotenv", post(import_dotenv_secrets))
        .route("/api/secrets/:name", put(upsert_secret).delete(delete_secret))
        .route(
            "/api/copilot/auth-status",
            get(check_copilot_auth_status).post(check_copilot_auth_status),
        )
        .route("/api/harness/status", get(harness_status))
        .route("/api/providers", get(list_providers))
        .route("/api/providers/select", post(select_provider))
        .route("/api/agents", get(list_agents))
        .route("/api/agents/generate", post(generate_agent))
        .route("/api/agents/:id", put(save_agent).delete(delete_agent))
        .route("/api/agents/:id/raw", get(get_agent_raw))
        .route("/api/agents/:id/trigger", post(trigger_agent))
        .route(
            "/api/automations",
            get(list_automations).post(create_automation),
        )
        .route(
            "/api/automations/:id",
            get(get_automation)
                .put(update_automation)
                .delete(delete_automation),
        )
        .route("/api/automations/:id/toggle", patch(toggle_automation))
        .route("/api/automations/:id/archive", post(archive_automation))
        .route("/api/automations/:id/events", get(list_automation_events))
        .route("/api/threads", get(list_threads).post(create_thread))
        .route("/api/threads/:id", patch(update_thread).delete(delete_thread))
        .route("/api/threads/:id/messages", get(list_messages).post(post_message))
        .route("/api/threads/:id/usage", get(get_thread_usage))
        .route("/api/threads/:id/cancel", post(cancel_thread_runs))
        .route("/api/approvals", get(list_approvals))
        .route("/api/approvals/:id/decide", post(decide_approval))
        .route("/api/memory", get(list_memory).post(save_memory))
        .route("/api/memory/search", post(search_memory))
        .route("/api/memory/:id", delete(delete_memory))
        .route("/api/kb/overview", get(kb_overview))
        .route(
            "/api/kb/page",
            get(kb_read_page).put(kb_write_page).delete(kb_delete_page),
        )
        .route("/api/kb/raw", post(kb_ingest_raw))
        .route("/api/kb/search", post(kb_search))
        .route("/api/kb/lint", post(kb_lint))
        .route("/api/kb/query", post(kb_query))
        .route("/api/kb/rebuild-index", post(kb_rebuild_index))
        .route("/api/kb/capture", post(capture_to_wiki))
        .route("/api/kb/librarian/run", post(kb_run_librarian))
        .route("/api/today", get(get_today_briefing))
        .route("/api/today/briefing", post(generate_today_briefing))
        .route("/api/tasks", get(list_tasks).post(create_tasks))
        .route("/api/tasks/:id", patch(update_task).delete(delete_task))
        .route("/api/integrations", get(list_integrations))
        .route("/api/mcp", get(list_integrations).post(create_mcp_integration))
        .route(
            "/api/mcp/config",
            get(get_mcp_config).put(save_mcp_config),
        )
        .route(
            "/api/mcp/:id",
            patch(toggle_mcp_integration)
                .put(update_mcp_integration)
                .delete(delete_mcp_integration),
        )
        .route("/api/mcp/:id/check", post(check_mcp_integration))
        .route("/api/traces", get(list_traces))
        .route("/api/traces/cleanup", post(cleanup_orphaned_traces))
        .route("/api/clarifications", get(list_clarifications))
        .route("/api/clarifications/:id/answer", post(answer_clarification))
        .route("/api/rules", get(list_rules))
        .route("/api/a2a/tasks", get(list_a2a_tasks))
        .route("/api/a2a/agents", get(list_a2a_agents))
        .route("/api/metrics", get(get_metrics))
        .route("/api/usage/summary", get(get_global_usage))
        .route("/api/usage/quota", get(get_usage_quota))
        .route("/api/events", get(list_events))
        .route("/api/events/recipes", get(get_event_recipes))
        .route("/api/events/test", post(publish_test_event))
        .route("/api/runs", get(list_runs))
        .route("/api/runs/:id/replay", post(replay_run))
        .route("/api/runs/:id/cancel", post(cancel_run))
        .route("/api/runs/:id/audit-bundle", get(get_run_audit_bundle))
        .route("/api/inbox/:source", post(ingest_inbox_event))
        .route("/api/external-threads", get(list_external_threads))
        .route("/api/subagents", get(list_subagents))
        .route("/api/subagents/:id", get(get_subagent))
        .route("/api/swarms", get(list_swarms).post(create_swarm))
        .route(
            "/api/swarms/:id",
            get(get_swarm)
                .patch(update_swarm_status)
                .delete(delete_swarm),
        )
        .route("/api/swarms/:id/stop", post(stop_swarm))
        .route("/api/swarms/:id/workers", post(add_swarm_worker))
        .route(
            "/api/swarms/:id/workers/:worker_id/stop",
            post(stop_swarm_worker),
        )
        .route(
            "/api/swarms/:id/workers/:worker_id/retry",
            post(retry_swarm_worker),
        )
        .route(
            "/api/swarms/:id/workers/:worker_id/diff",
            get(get_swarm_worker_diff),
        )
        .route(
            "/api/swarms/:id/workers/:worker_id/merge",
            post(merge_swarm_worker_worktree),
        )
        .route(
            "/api/swarms/:id/workers/:worker_id/model",
            patch(update_swarm_worker_model),
        )
        .route("/api/swarms/:id/messages", post(post_swarm_message))
        .route("/api/workspace/tree", get(workspace_tree))
        .route("/api/workspace/file", get(workspace_file))
        .route("/api/workspace/diff", get(workspace_diff))
        .route("/api/workspace/pick-folder", post(workspace_pick_folder))
        .route("/api/browser/status", get(browser_status))
        .route("/api/browser/start", post(browser_start))
        .route("/api/browser/stop", post(browser_stop))
        .route("/api/browser/tabs", get(browser_tabs).post(browser_new_tab))
        .route("/api/browser/tabs/:id/activate", post(browser_activate_tab))
        .route("/api/browser/tabs/:id", delete(browser_close_tab))
        .route("/ws/browser/:id", get(ws_browser_handler))
        .route("/ws", get(ws_handler))
        .merge(crate::attachments::router())
        .merge(crate::voice::router())
        .layer(middleware::from_fn_with_state(
            Arc::clone(&runtime),
            api_auth_middleware,
        ))
        .layer(cors)
        .with_state(runtime)
}

async fn health(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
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

async fn harness_status(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    Json(rt.harness_status().await)
}

async fn list_providers(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<ProvidersQuery>,
) -> impl IntoResponse {
    Json(rt.providers.status_with_refresh(q.refresh).await)
}

async fn select_provider(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<SelectProviderRequest>,
) -> impl IntoResponse {
    match rt.providers.set_active(&req.provider, req.model) {
        Ok(status) => {
            if let Err(err) = rt.persist_settings_to_toml() {
                tracing::debug!(error = %err, "failed to persist selected provider to config");
            }
            (StatusCode::OK, Json(json!(status))).into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Serialize)]
struct SettingsDaemonInfo {
    version: String,
    bind_addr: String,
    uptime_secs: u64,
    active_harness: String,
    agents_dir: String,
    db_path: String,
    mcp_config_path: String,
    knowledge_dir: String,
}

#[derive(Debug, Serialize)]
struct SettingsSecurityInfo {
    redact_secrets_in_logs: bool,
    api_token_env: String,
    api_token_configured: bool,
    inbox_secret_env: String,
    inbox_secret_configured: bool,
    teams_webhook_env: String,
    teams_webhook_configured: bool,
}

#[derive(Debug, Serialize)]
struct ProviderEnvStatus {
    id: String,
    label: String,
    env_var: String,
    configured: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    byok_type: Option<String>,
}

#[derive(Debug, Serialize)]
struct CopilotByokSettingsInfo {
    #[serde(rename = "type")]
    provider_type: String,
    wire_api: String,
    base_url: String,
    api_key_env: String,
    api_key_configured: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    bearer_token_env: Option<String>,
    bearer_token_configured: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    azure_api_version: Option<String>,
}

#[derive(Debug, Serialize)]
struct CopilotSettingsInfo {
    /// Active mode: "github" (native Copilot subscription) or "byok"
    mode: String,
    model: String,
    mock_mode: bool,
    github_token_configured: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    native_auth: Option<HarnessAuthStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    byok: Option<CopilotByokSettingsInfo>,
}

#[derive(Debug, Serialize)]
struct VoiceSettingsInfo {
    stt_provider: String,
    azure_endpoint: String,
    azure_deployment: String,
    azure_api_version: String,
    azure_api_key_env: String,
    azure_api_key_configured: bool,
    openai_base_url: String,
    openai_stt_model: String,
    openai_api_key_env: String,
    openai_api_key_configured: bool,
    gemini_base_url: String,
    gemini_stt_model: String,
    gemini_api_key_env: String,
    gemini_api_key_configured: bool,
    custom_label: String,
    custom_base_url: String,
    custom_stt_model: String,
    custom_api_key_env: String,
    custom_api_key_configured: bool,
    whisper_cli_path: Option<String>,
    whisper_model_path: Option<String>,
    local_whisper_available: bool,
    auto_send_after_dictation: bool,
    auto_speak_responses: bool,
    silence_timeout_ms: u64,
    active_provider: String,
    stt_available: bool,
}

#[derive(Debug, Serialize)]
struct SettingsResponse {
    config_path: String,
    daemon: SettingsDaemonInfo,
    default_working_directory: String,
    copilot: CopilotSettingsInfo,
    voice: VoiceSettingsInfo,
    notifications: NotificationsConfig,
    scheduler: SchedulerConfig,
    memory: MemoryConfig,
    guardrails: GuardrailsConfig,
    security: SettingsSecurityInfo,
    providers_env_status: Vec<ProviderEnvStatus>,
}

#[derive(Debug, Default, Deserialize)]
struct NotificationsPatch {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    notify_on_approval: Option<bool>,
    #[serde(default)]
    notify_on_clarification: Option<bool>,
    #[serde(default)]
    notify_on_auth_required: Option<bool>,
    #[serde(default)]
    notify_on_failure: Option<bool>,
    #[serde(default)]
    ui_base_url: Option<String>,
    #[serde(default)]
    quiet_hours_start: Option<u8>,
    #[serde(default)]
    quiet_hours_end: Option<u8>,
    #[serde(default)]
    clear_quiet_hours: Option<bool>,
    #[serde(default)]
    weekdays_only: Option<bool>,
    #[serde(default)]
    dedup_window_secs: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct SchedulerPatch {
    #[serde(default)]
    single_flight_per_agent: Option<bool>,
    #[serde(default)]
    quiet_hours_start: Option<u8>,
    #[serde(default)]
    quiet_hours_end: Option<u8>,
    #[serde(default)]
    clear_quiet_hours: Option<bool>,
    #[serde(default)]
    weekdays_only: Option<bool>,
    #[serde(default)]
    failure_backoff_base_secs: Option<u64>,
    #[serde(default)]
    failure_backoff_max_secs: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct MemoryPatch {
    #[serde(default)]
    proactive_wiki_recall: Option<bool>,
    #[serde(default)]
    auto_librarian_enabled: Option<bool>,
    #[serde(default)]
    librarian_hour_local: Option<u8>,
}

#[derive(Debug, Default, Deserialize)]
struct GuardrailsPatch {
    #[serde(default)]
    max_event_hops: Option<u8>,
    #[serde(default)]
    default_max_steps: Option<usize>,
    #[serde(default)]
    approval_timeout_secs: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct CopilotByokPatch {
    #[serde(rename = "type", default)]
    provider_type: Option<String>,
    #[serde(default)]
    wire_api: Option<String>,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    api_key_env: Option<String>,
    #[serde(default)]
    bearer_token_env: Option<String>,
    #[serde(default)]
    azure_api_version: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct CopilotPatch {
    /// "github" (native GitHub Copilot subscription) or "byok"
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    byok: Option<CopilotByokPatch>,
}

fn deserialize_optional_nullable_string<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Default, Deserialize)]
struct VoicePatch {
    #[serde(default)]
    stt_provider: Option<String>,
    #[serde(default)]
    azure_endpoint: Option<String>,
    #[serde(default)]
    azure_deployment: Option<String>,
    #[serde(default)]
    azure_api_version: Option<String>,
    #[serde(default)]
    azure_api_key_env: Option<String>,
    #[serde(default)]
    openai_base_url: Option<String>,
    #[serde(default)]
    openai_stt_model: Option<String>,
    #[serde(default)]
    openai_api_key_env: Option<String>,
    #[serde(default)]
    gemini_base_url: Option<String>,
    #[serde(default)]
    gemini_stt_model: Option<String>,
    #[serde(default)]
    gemini_api_key_env: Option<String>,
    #[serde(default)]
    custom_label: Option<String>,
    #[serde(default)]
    custom_base_url: Option<String>,
    #[serde(default)]
    custom_stt_model: Option<String>,
    #[serde(default)]
    custom_api_key_env: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_nullable_string")]
    whisper_cli_path: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_optional_nullable_string")]
    whisper_model_path: Option<Option<String>>,
    #[serde(default)]
    auto_send_after_dictation: Option<bool>,
    #[serde(default)]
    auto_speak_responses: Option<bool>,
    #[serde(default)]
    silence_timeout_ms: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct UpdateSettingsRequest {
    #[serde(default)]
    default_working_directory: Option<String>,
    #[serde(default)]
    redact_secrets_in_logs: Option<bool>,
    #[serde(default)]
    copilot: Option<CopilotPatch>,
    #[serde(default)]
    voice: Option<VoicePatch>,
    #[serde(default)]
    notifications: Option<NotificationsPatch>,
    #[serde(default)]
    scheduler: Option<SchedulerPatch>,
    #[serde(default)]
    memory: Option<MemoryPatch>,
    #[serde(default)]
    guardrails: Option<GuardrailsPatch>,
}

fn build_settings_response(rt: &AgentRuntime) -> SettingsResponse {
    let notifications = rt.notifications_config();
    let scheduler = rt.scheduler_config();
    let memory = rt.memory_config();
    let guardrails = rt.guardrails_config();
    let redact = rt.redact_secrets_enabled();
    let copilot_cfg = rt.copilot_config();
    let cached_native_auth = rt.cached_copilot_auth();
    let github_token_configured = CopilotSidecarProvider::has_real_github_token_in(&rt.secrets);

    let mut providers_env_status = Vec::new();

    // Copilot SDK sidecar / BYOK status (live)
    let active_byok = copilot_cfg.active_byok();
    let copilot_label = copilot_cfg
        .label
        .clone()
        .filter(|s| {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return false;
            }
            if active_byok.is_none() && trimmed.to_ascii_lowercase().contains("byok") {
                return false;
            }
            true
        })
        .unwrap_or_else(|| {
            if let Some(byok) = active_byok {
                if byok
                    .base_url
                    .to_ascii_lowercase()
                    .contains("generativelanguage.googleapis.com")
                {
                    "Copilot SDK (Gemini BYOK)".to_string()
                } else {
                    format!("Copilot SDK (BYOK · {})", byok.provider_type)
                }
            } else {
                "GitHub Copilot".to_string()
            }
        });

    if let Some(byok) = active_byok {
        let env_var = byok
            .bearer_token_env
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(byok.api_key_env.as_str())
            .to_string();
        let is_local =
            byok.base_url.contains("localhost") || byok.base_url.contains("127.0.0.1");
        providers_env_status.push(ProviderEnvStatus {
            id: "copilot".to_string(),
            label: copilot_label,
            configured: is_local
                || copilot_cfg.mock_mode
                || env_var.is_empty()
                || rt.secrets.is_configured(&env_var),
            env_var,
            endpoint: Some(byok.base_url.clone()),
            byok_type: Some(byok.provider_type.clone()),
        });
    } else {
        let native_configured = copilot_cfg.mock_mode
            || github_token_configured
            || cached_native_auth
                .as_ref()
                .map(|a| a.is_authenticated)
                .unwrap_or(true);
        let auth_label = if let Some(ref auth) = cached_native_auth {
            if auth.is_authenticated {
                auth.login
                    .as_deref()
                    .map(|l| format!("@{l}"))
                    .or_else(|| auth.auth_type.clone())
                    .unwrap_or_else(|| "GitHub Copilot".to_string())
            } else {
                "Copilot CLI login".to_string()
            }
        } else if github_token_configured {
            "GITHUB_TOKEN".to_string()
        } else {
            "Copilot CLI / GITHUB_TOKEN".to_string()
        };
        providers_env_status.push(ProviderEnvStatus {
            id: "copilot".to_string(),
            label: copilot_label,
            env_var: auth_label,
            configured: native_configured,
            endpoint: None,
            byok_type: None,
        });
    }

    let copilot_settings = CopilotSettingsInfo {
        mode: copilot_cfg.effective_mode().to_string(),
        model: copilot_cfg.model.clone(),
        mock_mode: copilot_cfg.mock_mode,
        github_token_configured,
        native_auth: cached_native_auth,
        byok: copilot_cfg.byok.as_ref().map(|b| {
            let bearer_configured = b
                .bearer_token_env
                .as_deref()
                .map(|name| rt.secrets.is_configured(name))
                .unwrap_or(false);
            CopilotByokSettingsInfo {
                provider_type: b.provider_type.clone(),
                wire_api: b.wire_api.clone(),
                base_url: b.base_url.clone(),
                api_key_env: b.api_key_env.clone(),
                api_key_configured: rt.secrets.is_configured(&b.api_key_env),
                bearer_token_env: b.bearer_token_env.clone(),
                bearer_token_configured: bearer_configured,
                azure_api_version: b.azure_api_version.clone(),
            }
        }),
    };

    let voice_cfg = rt.voice_config();
    let voice_status = crate::voice::compute_voice_status(rt);
    let voice_settings = VoiceSettingsInfo {
        stt_provider: voice_cfg.stt_provider.clone(),
        azure_endpoint: voice_cfg.azure_endpoint.clone(),
        azure_deployment: voice_cfg.azure_deployment.clone(),
        azure_api_version: voice_cfg.azure_api_version.clone(),
        azure_api_key_env: voice_cfg.azure_api_key_env.clone(),
        azure_api_key_configured: crate::voice::is_azure_voice_key_configured(rt, &voice_cfg),
        openai_base_url: voice_cfg.openai_base_url.clone(),
        openai_stt_model: voice_cfg.openai_stt_model.clone(),
        openai_api_key_env: voice_cfg.openai_api_key_env.clone(),
        openai_api_key_configured: crate::voice::is_openai_voice_key_configured(rt, &voice_cfg),
        gemini_base_url: voice_cfg.gemini_base_url.clone(),
        gemini_stt_model: voice_cfg.gemini_stt_model.clone(),
        gemini_api_key_env: voice_cfg.gemini_api_key_env.clone(),
        gemini_api_key_configured: crate::voice::is_gemini_voice_key_configured(rt, &voice_cfg),
        custom_label: voice_cfg.custom_label.clone(),
        custom_base_url: voice_cfg.custom_base_url.clone(),
        custom_stt_model: voice_cfg.custom_stt_model.clone(),
        custom_api_key_env: voice_cfg.custom_api_key_env.clone(),
        custom_api_key_configured: crate::voice::is_custom_voice_key_configured(rt, &voice_cfg),
        whisper_cli_path: voice_cfg.whisper_cli_path.clone(),
        whisper_model_path: voice_cfg.whisper_model_path.clone(),
        local_whisper_available: voice_status.local_whisper_available,
        auto_send_after_dictation: voice_cfg.auto_send_after_dictation,
        auto_speak_responses: voice_cfg.auto_speak_responses,
        silence_timeout_ms: voice_cfg.silence_timeout_ms,
        active_provider: voice_status.active_provider,
        stt_available: voice_status.stt_available,
    };

    SettingsResponse {
        config_path: rt.config_path.to_string_lossy().to_string(),
        daemon: SettingsDaemonInfo {
            version: env!("CARGO_PKG_VERSION").to_string(),
            bind_addr: rt.cfg.daemon.bind_addr.clone(),
            uptime_secs: rt.started_at.elapsed().as_secs(),
            active_harness: rt.harness.name().to_string(),
            agents_dir: rt.cfg.daemon.agents_dir.clone(),
            db_path: rt.cfg.daemon.db_path.clone(),
            mcp_config_path: rt.cfg.daemon.mcp_config_path.clone(),
            knowledge_dir: rt.cfg.daemon.knowledge_dir.clone(),
        },
        default_working_directory: rt.current_default_working_directory(),
        copilot: copilot_settings,
        voice: voice_settings,
        security: SettingsSecurityInfo {
            redact_secrets_in_logs: redact,
            api_token_env: rt.cfg.security.api_token_env.clone(),
            api_token_configured: rt.secrets.is_configured(&rt.cfg.security.api_token_env),
            inbox_secret_env: rt.cfg.security.inbox_secret_env.clone(),
            inbox_secret_configured: rt.secrets.is_configured(&rt.cfg.security.inbox_secret_env),
            teams_webhook_env: notifications.teams_webhook_url_env.clone(),
            teams_webhook_configured: rt
                .secrets
                .is_configured(&notifications.teams_webhook_url_env),
        },
        notifications,
        scheduler,
        memory,
        guardrails,
        providers_env_status,
    }
}

async fn get_settings(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    Json(build_settings_response(&rt))
}

async fn check_copilot_auth_status(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match rt.harness.copilot_auth_status().await {
        Ok(auth) => {
            if let Ok(mut guard) = rt.live_copilot_auth.write() {
                *guard = Some(auth.clone());
            }
            (StatusCode::OK, Json(json!(auth))).into_response()
        }
        Err(err) => {
            let status = HarnessAuthStatus {
                is_authenticated: false,
                auth_type: None,
                host: None,
                login: None,
                status_message: Some(err.to_string()),
            };
            if let Ok(mut guard) = rt.live_copilot_auth.write() {
                *guard = Some(status.clone());
            }
            (StatusCode::OK, Json(json!(status))).into_response()
        }
    }
}

async fn update_settings(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<UpdateSettingsRequest>,
) -> impl IntoResponse {
    if let Some(raw_dir) = req.default_working_directory {
        let trimmed = raw_dir.trim().to_string();
        if !trimmed.is_empty() {
            let p = PathBuf::from(&trimmed);
            if !p.exists() || !p.is_dir() {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": format!("default working directory `{trimmed}` does not exist or is not a folder") })),
                )
                    .into_response();
            }
            if let Ok(mut guard) = rt.live_default_working_directory.write() {
                *guard = trimmed;
            }
        }
    }

    if let Some(redact) = req.redact_secrets_in_logs {
        if let Ok(mut guard) = rt.live_redact_secrets.write() {
            *guard = redact;
        }
    }

    if let Some(patch) = req.notifications {
        if let Ok(mut guard) = rt.live_notifications.write() {
            if let Some(v) = patch.enabled {
                guard.enabled = v;
            }
            if let Some(v) = patch.notify_on_approval {
                guard.notify_on_approval = v;
            }
            if let Some(v) = patch.notify_on_clarification {
                guard.notify_on_clarification = v;
            }
            if let Some(v) = patch.notify_on_auth_required {
                guard.notify_on_auth_required = v;
            }
            if let Some(v) = patch.notify_on_failure {
                guard.notify_on_failure = v;
            }
            if let Some(v) = patch.ui_base_url {
                let trimmed = v.trim();
                if !trimmed.is_empty() {
                    guard.ui_base_url = trimmed.to_string();
                }
            }
            if patch.clear_quiet_hours == Some(true) {
                guard.quiet_hours_start = None;
                guard.quiet_hours_end = None;
            } else {
                if let Some(h) = patch.quiet_hours_start {
                    guard.quiet_hours_start = Some(h.min(23));
                }
                if let Some(h) = patch.quiet_hours_end {
                    guard.quiet_hours_end = Some(h.min(23));
                }
            }
            if let Some(v) = patch.weekdays_only {
                guard.weekdays_only = v;
            }
            if let Some(v) = patch.dedup_window_secs {
                guard.dedup_window_secs = v.min(86_400);
            }
        }
    }

    if let Some(patch) = req.scheduler {
        if let Ok(mut guard) = rt.live_scheduler.write() {
            if let Some(v) = patch.single_flight_per_agent {
                guard.single_flight_per_agent = v;
            }
            if patch.clear_quiet_hours == Some(true) {
                guard.quiet_hours_start = None;
                guard.quiet_hours_end = None;
            } else {
                if let Some(h) = patch.quiet_hours_start {
                    guard.quiet_hours_start = Some(h.min(23));
                }
                if let Some(h) = patch.quiet_hours_end {
                    guard.quiet_hours_end = Some(h.min(23));
                }
            }
            if let Some(v) = patch.weekdays_only {
                guard.weekdays_only = v;
            }
            if let Some(v) = patch.failure_backoff_base_secs {
                guard.failure_backoff_base_secs = v.clamp(5, 3600);
            }
            if let Some(v) = patch.failure_backoff_max_secs {
                guard.failure_backoff_max_secs = v.clamp(30, 86_400);
            }
        }
    }

    if let Some(patch) = req.memory {
        if let Ok(mut guard) = rt.live_memory.write() {
            if let Some(v) = patch.proactive_wiki_recall {
                guard.proactive_wiki_recall = v;
            }
            if let Some(v) = patch.auto_librarian_enabled {
                guard.auto_librarian_enabled = v;
            }
            if let Some(h) = patch.librarian_hour_local {
                guard.librarian_hour_local = h.min(23);
            }
        }
    }

    if let Some(patch) = req.guardrails {
        if let Ok(mut guard) = rt.live_guardrails.write() {
            if let Some(v) = patch.max_event_hops {
                guard.max_event_hops = v.clamp(1, 16);
            }
            if let Some(v) = patch.default_max_steps {
                guard.default_max_steps = v.clamp(1, 100);
            }
            if let Some(v) = patch.approval_timeout_secs {
                guard.approval_timeout_secs = v.clamp(60, 604_800);
            }
        }
    }

    if let Some(patch) = req.copilot {
        let mut next_cfg = rt.copilot_config();
        let prev_mode = next_cfg.effective_mode().to_string();
        let prev_base_url = next_cfg
            .byok
            .as_ref()
            .map(|b| b.base_url.trim().to_string())
            .unwrap_or_default();

        if let Some(byok_patch) = patch.byok {
            let byok = next_cfg.byok.get_or_insert_with(|| CopilotByokConfig {
                provider_type: "openai".to_string(),
                wire_api: "completions".to_string(),
                base_url: String::new(),
                api_key_env: "GEMINI_API_KEY".to_string(),
                bearer_token_env: None,
                azure_api_version: None,
            });
            if let Some(t) = byok_patch.provider_type {
                let norm = t.trim().to_ascii_lowercase();
                if matches!(norm.as_str(), "openai" | "azure" | "anthropic") {
                    byok.provider_type = norm;
                }
            }
            if let Some(w) = byok_patch.wire_api {
                let norm = w.trim().to_ascii_lowercase();
                if matches!(norm.as_str(), "completions" | "responses") {
                    byok.wire_api = norm;
                }
            }
            if let Some(u) = byok_patch.base_url {
                byok.base_url = u.trim().to_string();
            }
            if let Some(k) = byok_patch.api_key_env {
                byok.api_key_env = k.trim().to_string();
            }
            if let Some(b) = byok_patch.bearer_token_env {
                let trimmed = b.trim().to_string();
                byok.bearer_token_env = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed)
                };
            }
            if let Some(v) = byok_patch.azure_api_version {
                let trimmed = v.trim().to_string();
                byok.azure_api_version = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed)
                };
            }
        }

        if let Some(raw_mode) = patch.mode {
            let norm = raw_mode.trim().to_ascii_lowercase();
            match norm.as_str() {
                "github" | "native" | "default" | "copilot" => {
                    next_cfg.mode = Some("github".to_string());
                }
                "byok" => {
                    let has_url = next_cfg
                        .byok
                        .as_ref()
                        .is_some_and(|b| !b.base_url.trim().is_empty());
                    if !has_url {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({
                                "error": "BYOK mode requires a Base URL (e.g. https://generativelanguage.googleapis.com/v1beta/openai)"
                            })),
                        )
                            .into_response();
                    }
                    next_cfg.mode = Some("byok".to_string());
                }
                _ => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({
                            "error": format!("unsupported Copilot mode `{raw_mode}`; expected `github` or `byok`")
                        })),
                    )
                        .into_response();
                }
            }
        }

        let next_mode = next_cfg.effective_mode().to_string();
        let next_base_url = next_cfg
            .byok
            .as_ref()
            .map(|b| b.base_url.trim().to_string())
            .unwrap_or_default();
        let mode_changed = prev_mode != next_mode;
        let endpoint_changed = prev_base_url != next_base_url;

        if let Some(model) = patch.model {
            let trimmed = model.trim();
            if !trimmed.is_empty() {
                next_cfg.model = trimmed.to_string();
            }
        } else if mode_changed {
            // Pick a sensible default model when toggling between Native GitHub Copilot and BYOK
            if next_mode == "github" {
                let lower = next_cfg.model.to_ascii_lowercase();
                if lower.starts_with("gemini-4-")
                    || lower.starts_with("gemini-3.")
                    || next_cfg.model.trim().is_empty()
                {
                    next_cfg.model = "gpt-4.1".to_string();
                }
            } else if next_mode == "byok" {
                let is_gemini = next_base_url
                    .to_ascii_lowercase()
                    .contains("generativelanguage.googleapis.com");
                if is_gemini && !next_cfg.model.to_ascii_lowercase().starts_with("gemini-") {
                    next_cfg.model = "gemini-4-hydrogen".to_string();
                }
            }
        }

        if mode_changed || endpoint_changed {
            // Clear stale static model list & stale mode-specific label so dynamic metadata & live discovery take over
            next_cfg.available_models.clear();
            if let Some(ref lbl) = next_cfg.label {
                let lower = lbl.to_ascii_lowercase();
                if lower.contains("byok") || lower == "github copilot" || lower == "copilot sdk" {
                    next_cfg.label = None;
                }
            }
        }

        let new_model = next_cfg.model.clone();
        if let Ok(mut guard) = rt.live_copilot.write() {
            *guard = next_cfg;
        }
        if mode_changed || endpoint_changed {
            rt.providers.invalidate_discovered_models("copilot");
            rt.providers
                .set_active_model_if_provider("copilot", Some(new_model));
        }
    }

    let mut voice_updated = false;
    if let Some(patch) = req.voice {
        let mut next_voice = rt.voice_config();

        if let Some(raw_provider) = patch.stt_provider {
            let norm = raw_provider.trim().to_ascii_lowercase();
            if !matches!(
                norm.as_str(),
                "auto"
                    | "azure_openai"
                    | "openai"
                    | "gemini"
                    | "custom_openai"
                    | "local_whisper"
                    | "browser"
            ) {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": format!(
                            "unsupported voice stt_provider `{raw_provider}`; expected auto, azure_openai, openai, gemini, custom_openai, local_whisper, or browser"
                        )
                    })),
                )
                    .into_response();
            }
            next_voice.stt_provider = norm;
        }

        if let Some(v) = patch.azure_endpoint {
            next_voice.azure_endpoint = v.trim().to_string();
        }
        if let Some(v) = patch.azure_deployment {
            next_voice.azure_deployment = v.trim().to_string();
        }
        if let Some(v) = patch.azure_api_version {
            let trimmed = v.trim();
            next_voice.azure_api_version = if trimmed.is_empty() {
                default_voice_azure_api_version()
            } else {
                trimmed.to_string()
            };
        }
        if let Some(v) = patch.azure_api_key_env {
            let trimmed = v.trim();
            next_voice.azure_api_key_env = if trimmed.is_empty() {
                default_voice_azure_api_key_env()
            } else {
                match validate_secret_name(trimmed) {
                    Ok(valid) => valid,
                    Err(err) => {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": format!("invalid azure_api_key_env: {err}") })),
                        )
                            .into_response();
                    }
                }
            };
            rt.secrets.register_secret_key_name(&next_voice.azure_api_key_env);
        }

        if let Some(v) = patch.openai_base_url {
            let trimmed = v.trim();
            next_voice.openai_base_url = if trimmed.is_empty() {
                default_voice_openai_base_url()
            } else {
                trimmed.to_string()
            };
        }
        if let Some(v) = patch.openai_stt_model {
            let trimmed = v.trim();
            next_voice.openai_stt_model = if trimmed.is_empty() {
                default_voice_openai_stt_model()
            } else {
                trimmed.to_string()
            };
        }
        if let Some(v) = patch.openai_api_key_env {
            let trimmed = v.trim();
            next_voice.openai_api_key_env = if trimmed.is_empty() {
                default_voice_openai_api_key_env()
            } else {
                match validate_secret_name(trimmed) {
                    Ok(valid) => valid,
                    Err(err) => {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": format!("invalid openai_api_key_env: {err}") })),
                        )
                            .into_response();
                    }
                }
            };
            rt.secrets.register_secret_key_name(&next_voice.openai_api_key_env);
        }

        if let Some(v) = patch.gemini_base_url {
            let trimmed = v.trim();
            next_voice.gemini_base_url = if trimmed.is_empty() {
                default_voice_gemini_base_url()
            } else {
                trimmed.to_string()
            };
        }
        if let Some(v) = patch.gemini_stt_model {
            let trimmed = v.trim();
            next_voice.gemini_stt_model = if trimmed.is_empty() {
                default_voice_gemini_stt_model()
            } else {
                trimmed.to_string()
            };
        }
        if let Some(v) = patch.gemini_api_key_env {
            let trimmed = v.trim();
            next_voice.gemini_api_key_env = if trimmed.is_empty() {
                default_voice_gemini_api_key_env()
            } else {
                match validate_secret_name(trimmed) {
                    Ok(valid) => valid,
                    Err(err) => {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": format!("invalid gemini_api_key_env: {err}") })),
                        )
                            .into_response();
                    }
                }
            };
            rt.secrets.register_secret_key_name(&next_voice.gemini_api_key_env);
        }

        if let Some(v) = patch.custom_label {
            let trimmed = v.trim();
            next_voice.custom_label = if trimmed.is_empty() {
                default_voice_custom_label()
            } else {
                trimmed.to_string()
            };
        }
        if let Some(v) = patch.custom_base_url {
            next_voice.custom_base_url = v.trim().to_string();
        }
        if let Some(v) = patch.custom_stt_model {
            let trimmed = v.trim();
            next_voice.custom_stt_model = if trimmed.is_empty() {
                default_voice_custom_stt_model()
            } else {
                trimmed.to_string()
            };
        }
        if let Some(v) = patch.custom_api_key_env {
            let trimmed = v.trim();
            next_voice.custom_api_key_env = if trimmed.is_empty() {
                default_voice_custom_api_key_env()
            } else {
                match validate_secret_name(trimmed) {
                    Ok(valid) => valid,
                    Err(err) => {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": format!("invalid custom_api_key_env: {err}") })),
                        )
                            .into_response();
                    }
                }
            };
            rt.secrets.register_secret_key_name(&next_voice.custom_api_key_env);
        }

        if let Some(opt_path) = patch.whisper_cli_path {
            next_voice.whisper_cli_path = opt_path
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
        }
        if let Some(opt_path) = patch.whisper_model_path {
            next_voice.whisper_model_path = opt_path
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
        }
        if let Some(v) = patch.auto_send_after_dictation {
            next_voice.auto_send_after_dictation = v;
        }
        if let Some(v) = patch.auto_speak_responses {
            next_voice.auto_speak_responses = v;
        }
        if let Some(v) = patch.silence_timeout_ms {
            next_voice.silence_timeout_ms = v.clamp(300, 30_000);
        }

        if let Ok(mut guard) = rt.live_voice.write() {
            *guard = next_voice;
        }
        voice_updated = true;
    }

    if let Err(err) = rt.persist_settings_to_toml() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("settings updated in memory but failed to save config: {err}") })),
        )
            .into_response();
    }

    rt.bus.publish_ephemeral(BusEvent::new(
        "control_plane.settings_updated",
        EventKind::CustomTopic,
        None,
        None,
        None,
        CorrelationContext::root(),
        json!({ "source": "settings_api" }),
    ));

    if voice_updated {
        rt.bus.publish_ephemeral(BusEvent::new(
            "control_plane.voice_updated",
            EventKind::CustomTopic,
            None,
            None,
            None,
            CorrelationContext::root(),
            json!({ "source": "settings_api" }),
        ));
    }

    (StatusCode::OK, Json(build_settings_response(&rt))).into_response()
}

async fn list_agents(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    Json(rt.list_agent_summaries())
}

async fn get_agent_raw(
    State(rt): State<Arc<AgentRuntime>>,
    Path(agent_id): Path<String>,
) -> impl IntoResponse {
    let sanitized = sanitize_agent_id(&agent_id);
    if sanitized.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid agent id" })),
        )
            .into_response();
    }

    let path = PathBuf::from(&rt.cfg.daemon.agents_dir)
        .join(&sanitized)
        .join("AGENT.md");

    let raw = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(_) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": format!("AGENT.md not found for `{sanitized}`") })),
            )
                .into_response();
        }
    };

    match AgentDefinition::from_markdown_str(&raw, path) {
        Ok(def) => (StatusCode::OK, Json(agent_raw_payload(&rt, &def, raw))).into_response(),
        Err(err) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn save_agent(
    State(rt): State<Arc<AgentRuntime>>,
    Path(agent_id): Path<String>,
    Json(req): Json<SaveAgentRequest>,
) -> impl IntoResponse {
    let sanitized = sanitize_agent_id(&agent_id);
    if sanitized.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "agent id must contain [a-z0-9_-]" })),
        )
            .into_response();
    }

    let dir = PathBuf::from(&rt.cfg.daemon.agents_dir).join(&sanitized);
    let path = dir.join("AGENT.md");

    let parsed = match AgentDefinition::from_markdown_str(&req.raw, path.clone()) {
        Ok(def) => def,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    if let Err(err) = fs::create_dir_all(&dir) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("failed to create agent dir: {err}") })),
        )
            .into_response();
    }

    if let Err(err) = fs::write(&path, &req.raw) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("failed to write AGENT.md: {err}") })),
        )
            .into_response();
    }

    if let Err(err) = rt.reload_agents() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("saved file but failed to reload agents: {err}") })),
        )
            .into_response();
    }

    let agent_summary = rt
        .list_agent_summaries()
        .into_iter()
        .find(|a| a.id == sanitized || a.id == parsed.meta.id);

    (
        StatusCode::OK,
        Json(json!({
            "saved": true,
            "id": sanitized,
            "agent": agent_summary,
        })),
    )
        .into_response()
}

async fn delete_agent(
    State(rt): State<Arc<AgentRuntime>>,
    Path(agent_id): Path<String>,
) -> impl IntoResponse {
    let sanitized = sanitize_agent_id(&agent_id);
    if sanitized.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid agent id" })),
        )
            .into_response();
    }
    if sanitized == "jarvis" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "`jarvis` is the primary assistant and cannot be deleted" })),
        )
            .into_response();
    }

    let dir = PathBuf::from(&rt.cfg.daemon.agents_dir).join(&sanitized);
    if dir.exists() {
        if let Err(err) = fs::remove_dir_all(&dir) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("failed to delete agent directory: {err}") })),
            )
                .into_response();
        }
    }

    let _ = rt.reload_agents();
    (
        StatusCode::OK,
        Json(json!({ "deleted": true, "id": sanitized })),
    )
        .into_response()
}

async fn generate_agent(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<GenerateAgentRequest>,
) -> impl IntoResponse {
    let desc = req.description.trim();
    if desc.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "description is required" })),
        )
            .into_response();
    }

    let (provider, model_override) = match rt.providers.resolve(None) {
        Ok(resolved) => resolved,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    let configured_mcps: Vec<String> = rt
        .mcp_servers_snapshot()
        .into_iter()
        .filter(|s| s.enabled)
        .map(|s| s.name)
        .collect();
    let mcp_hint = if configured_mcps.is_empty() {
        "none currently configured (use `[]`)".to_string()
    } else {
        format!("[{}]", configured_mcps.join(", "))
    };
    let kb_dir = rt.kb.root_dir_display();

    let system_prompt = format!(
        r#"You are the Jarvis Agent Studio generator.
Given a user's plain-English description, output ONLY a valid Jarvis AGENT.md file starting with YAML frontmatter delimited by `---` and followed by a concise, actionable Markdown runbook.
Do NOT wrap the response in markdown code fences.
Do NOT invoke any tools, shell commands, or file operations — reply directly with the raw AGENT.md text only.

Jarvis executes agents through its full agent harness with native workspace tools (`view`, `create`, `edit`, `glob`, `grep`, `powershell`, `web_fetch`, `task`, `ask_user`), connected MCP servers ({mcp_hint}), and the user's Personal Knowledge Base (LLM Wiki at `{kb_dir}` with `index.md`, `wiki/`, `raw/`, `log.md`).

Required YAML frontmatter fields:
- id: lowercase kebab-case identifier (letters, digits, hyphens only)
- name: human-readable agent title
- version: "1.0.0"
- description: one-sentence summary
- enabled: true
- permission_mode: manual | assisted | allow-all
- agent_mode: interactive | plan | autopilot
- fresh_thread_per_run: true
- max_steps: 10
- triggers: list of trigger objects, e.g. `[{{ type: manual }}]`, `[{{ type: cron, expression: "0 0 9 * * *" }}]`, or `[{{ type: interval, every_secs: 3600 }}]`
- mcp_servers: subset of configured MCP servers ({mcp_hint}) or `[]`
- tools: optional list of legacy tool names if needed, otherwise `[]` (harness tools are automatically available)
- permissions:
    network: none | restricted | open
    filesystem: read-only | isolated-write | full-access
    execution: sandbox-only | host-allowed
    auto_approve_tools: []
    require_approval_tools: []
"#
    );

    let messages = vec![
        ChatMessage {
            role: "system".to_string(),
            content: system_prompt.to_string(),
            images: Vec::new(),
            tool_call_id: None,
            name: None,
        },
        ChatMessage {
            role: "user".to_string(),
            content: format!("Create a Jarvis AGENT.md for this agent:\n{desc}"),
            images: Vec::new(),
            tool_call_id: None,
            name: None,
        },
    ];

    let response = match provider
        .complete(model_override.as_deref(), &messages, &[])
        .await
    {
        Ok(resp) => resp,
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": format!("provider generation failed: {err}") })),
            )
                .into_response();
        }
    };

    let raw_candidate = strip_code_fences(response.content.as_deref().unwrap_or_default());
    if raw_candidate.trim().is_empty() {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": "provider returned an empty response while generating AGENT.md" })),
        )
            .into_response();
    }
    let virtual_path = PathBuf::from("generated/AGENT.md");

    match AgentDefinition::from_markdown_str(&raw_candidate, virtual_path.clone()) {
        Ok(def) => {
            (StatusCode::OK, Json(agent_raw_payload(&rt, &def, raw_candidate))).into_response()
        }
        Err(_) => {
            let fallback_id = derive_agent_id(desc);
            let escaped_desc = desc.replace('"', "'");
            let fallback_raw = format!(
                "---\nid: {fallback_id}\nname: \"Generated Agent\"\nversion: \"1.0.0\"\ndescription: \"{escaped_desc}\"\nenabled: true\npermission_mode: assisted\nagent_mode: autopilot\nfresh_thread_per_run: true\nmax_steps: 10\ntriggers:\n  - type: manual\nmcp_servers: []\ntools: []\npermissions:\n  network: restricted\n  filesystem: read-only\n  execution: sandbox-only\n  auto_approve_tools: []\n  require_approval_tools: []\n---\n\n# Runbook\n\n{raw_candidate}\n"
            );
            match AgentDefinition::from_markdown_str(&fallback_raw, virtual_path) {
                Ok(def) => (
                    StatusCode::OK,
                    Json(agent_raw_payload(&rt, &def, fallback_raw)),
                )
                    .into_response(),
                Err(err) => (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({ "error": format!("generated AGENT.md was invalid: {err}") })),
                )
                    .into_response(),
            }
        }
    }
}

async fn trigger_agent(
    State(rt): State<Arc<AgentRuntime>>,
    Path(agent_id): Path<String>,
    Json(req): Json<TriggerAgentRequest>,
) -> impl IntoResponse {
    match rt
        .trigger_agent_with_fresh_thread(
            &agent_id,
            req.prompt,
            req.thread_id,
            req.fresh_thread,
            "manual",
            CorrelationContext::root(),
            req.dry_run,
            req.attachments,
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

fn slugify_automation_id(input: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in input.trim().to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if (ch == '-' || ch == '_' || ch.is_whitespace()) && !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

fn normalize_opt_string(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn normalize_automation_permission_mode(mode: Option<String>) -> Option<String> {
    let raw = normalize_opt_string(mode)?;
    let normalized = match raw.to_lowercase().as_str() {
        "allow-all" | "allow_all" | "autopilot" => "allow-all",
        "assisted" => "assisted",
        _ => "manual",
    };
    Some(normalized.to_string())
}

fn normalize_automation_agent_mode(mode: Option<String>) -> Option<String> {
    let raw = normalize_opt_string(mode)?;
    let normalized = match raw.to_lowercase().as_str() {
        "plan" => "plan",
        "interactive" => "interactive",
        _ => "autopilot",
    };
    Some(normalized.to_string())
}

async fn list_automations(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    Json(rt.list_automations())
}

async fn get_automation(
    State(rt): State<Arc<AgentRuntime>>,
    Path(automation_id): Path<String>,
) -> impl IntoResponse {
    let sanitized = sanitize_agent_id(&automation_id);
    if sanitized.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid automation id" })),
        )
            .into_response();
    }
    match rt.get_automation(&sanitized) {
        Ok(record) => (StatusCode::OK, Json(json!(record))).into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn create_automation(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<UpsertAutomationRequest>,
) -> impl IntoResponse {
    let name = req.name.trim();
    if name.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "automation name is required" })),
        )
            .into_response();
    }
    if req.instructions.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "automation instructions/prompt are required" })),
        )
            .into_response();
    }

    let candidate_id = req
        .id
        .as_deref()
        .map(sanitize_agent_id)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| slugify_automation_id(name));

    if candidate_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "could not derive a valid id (use letters, digits, hyphens)" })),
        )
            .into_response();
    }
    if candidate_id == "jarvis" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "`jarvis` is reserved for the primary assistant" })),
        )
            .into_response();
    }

    let triggers = if req.triggers.is_empty() {
        vec![TriggerSpec::Manual]
    } else {
        req.triggers
    };
    if let Err(err) = validate_triggers(&triggers) {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))).into_response();
    }

    let dir = PathBuf::from(&rt.cfg.daemon.agents_dir).join(&candidate_id);
    let path = dir.join("AGENT.md");
    if path.exists() {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": format!("automation `{candidate_id}` already exists") })),
        )
            .into_response();
    }

    let archived = req.archived.unwrap_or(false);
    let enabled = if archived { false } else { req.enabled };
    let archived_at = if archived {
        Some(chrono::Utc::now().to_rfc3339())
    } else {
        None
    };

    let def = AgentDefinition {
        meta: AgentFrontmatter {
            id: candidate_id.clone(),
            name: name.to_string(),
            version: "1.0.0".to_string(),
            description: req.description.trim().to_string(),
            enabled,
            provider: None,
            model: normalize_opt_string(req.model),
            working_directory: normalize_opt_string(req.working_directory),
            permission_mode: normalize_automation_permission_mode(req.permission_mode),
            agent_mode: normalize_automation_agent_mode(req.agent_mode)
                .or_else(|| Some("autopilot".to_string())),
            fresh_thread_per_run: Some(req.fresh_thread_per_run.unwrap_or(true)),
            max_steps: req.max_steps.unwrap_or(10).clamp(1, 50),
            triggers,
            mcp_servers: req
                .mcp_servers
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            tools: Vec::new(),
            permissions: AgentPermissions::default(),
            archived,
            archived_at,
            archetype: None,
            autonomy_tier: None,
            default_budget: None,
            memory_scope: None,
            tags: Vec::new(),
            draft: false,
            last_dry_run_at: None,
            last_dry_run_passed: None,
        },
        instructions: req.instructions.trim().to_string(),
        source_path: path.clone(),
    };

    let markdown = match def.to_markdown_string() {
        Ok(s) => s,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    if let Err(err) = fs::create_dir_all(&dir) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("failed to create automation dir: {err}") })),
        )
            .into_response();
    }
    if let Err(err) = fs::write(&path, markdown) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("failed to write AGENT.md: {err}") })),
        )
            .into_response();
    }

    if let Err(err) = rt.reload_agents() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("saved automation but failed to reload: {err}") })),
        )
            .into_response();
    }

    match rt.get_automation(&candidate_id) {
        Ok(record) => (StatusCode::CREATED, Json(json!(record))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn update_automation(
    State(rt): State<Arc<AgentRuntime>>,
    Path(automation_id): Path<String>,
    Json(req): Json<UpsertAutomationRequest>,
) -> impl IntoResponse {
    let sanitized = sanitize_agent_id(&automation_id);
    if sanitized.is_empty() || sanitized == "jarvis" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid automation id" })),
        )
            .into_response();
    }

    let name = req.name.trim();
    if name.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "automation name is required" })),
        )
            .into_response();
    }
    if req.instructions.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "automation instructions/prompt are required" })),
        )
            .into_response();
    }

    let triggers = if req.triggers.is_empty() {
        vec![TriggerSpec::Manual]
    } else {
        req.triggers
    };
    if let Err(err) = validate_triggers(&triggers) {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))).into_response();
    }

    let dir = PathBuf::from(&rt.cfg.daemon.agents_dir).join(&sanitized);
    let path = dir.join("AGENT.md");
    let existing = rt.get_agent(&sanitized).ok();
    let now_utc = chrono::Utc::now();
    let has_future_once = triggers.iter().any(|t| match t {
        TriggerSpec::Once { run_at } => chrono::DateTime::parse_from_rfc3339(run_at.trim())
            .map(|dt| dt.with_timezone(&chrono::Utc) > now_utc)
            .unwrap_or(false),
        _ => false,
    });
    let (archived, archived_at, enabled) = match req.archived {
        Some(true) => (
            true,
            existing
                .as_ref()
                .and_then(|a| a.meta.archived_at.clone())
                .or_else(|| Some(now_utc.to_rfc3339())),
            false,
        ),
        Some(false) => (false, None, req.enabled),
        None => {
            let was_archived = existing.as_ref().map(|a| a.meta.archived).unwrap_or(false);
            if was_archived && req.enabled && has_future_once {
                (false, None, true)
            } else {
                (
                    was_archived,
                    existing.as_ref().and_then(|a| a.meta.archived_at.clone()),
                    if was_archived { false } else { req.enabled },
                )
            }
        }
    };

    let def = AgentDefinition {
        meta: AgentFrontmatter {
            id: sanitized.clone(),
            name: name.to_string(),
            version: existing
                .as_ref()
                .map(|a| a.meta.version.clone())
                .unwrap_or_else(|| "1.0.0".to_string()),
            description: req.description.trim().to_string(),
            enabled,
            provider: existing.as_ref().and_then(|a| a.meta.provider.clone()),
            model: normalize_opt_string(req.model),
            working_directory: normalize_opt_string(req.working_directory),
            permission_mode: normalize_automation_permission_mode(req.permission_mode),
            agent_mode: normalize_automation_agent_mode(req.agent_mode)
                .or_else(|| Some("autopilot".to_string())),
            fresh_thread_per_run: Some(req.fresh_thread_per_run.unwrap_or(true)),
            max_steps: req
                .max_steps
                .or_else(|| existing.as_ref().map(|a| a.meta.max_steps))
                .unwrap_or(10)
                .clamp(1, 50),
            triggers,
            mcp_servers: req
                .mcp_servers
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            tools: existing
                .as_ref()
                .map(|a| a.meta.tools.clone())
                .unwrap_or_default(),
            permissions: existing
                .as_ref()
                .map(|a| a.meta.permissions.clone())
                .unwrap_or_default(),
            archived,
            archived_at,
            archetype: existing.as_ref().and_then(|a| a.meta.archetype),
            autonomy_tier: existing.as_ref().and_then(|a| a.meta.autonomy_tier),
            default_budget: existing.as_ref().and_then(|a| a.meta.default_budget.clone()),
            memory_scope: existing.as_ref().and_then(|a| a.meta.memory_scope.clone()),
            tags: existing
                .as_ref()
                .map(|a| a.meta.tags.clone())
                .unwrap_or_default(),
            draft: existing.as_ref().map(|a| a.meta.draft).unwrap_or(false),
            last_dry_run_at: existing
                .as_ref()
                .and_then(|a| a.meta.last_dry_run_at.clone()),
            last_dry_run_passed: existing.as_ref().and_then(|a| a.meta.last_dry_run_passed),
        },
        instructions: req.instructions.trim().to_string(),
        source_path: path.clone(),
    };

    let markdown = match def.to_markdown_string() {
        Ok(s) => s,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    if let Err(err) = fs::create_dir_all(&dir) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("failed to create automation dir: {err}") })),
        )
            .into_response();
    }
    if let Err(err) = fs::write(&path, markdown) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("failed to write AGENT.md: {err}") })),
        )
            .into_response();
    }

    if let Err(err) = rt.reload_agents() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("saved automation but failed to reload: {err}") })),
        )
            .into_response();
    }

    match rt.get_automation(&sanitized) {
        Ok(record) => (StatusCode::OK, Json(json!(record))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn toggle_automation(
    State(rt): State<Arc<AgentRuntime>>,
    Path(automation_id): Path<String>,
    Json(req): Json<ToggleAutomationRequest>,
) -> impl IntoResponse {
    let sanitized = sanitize_agent_id(&automation_id);
    if sanitized.is_empty() || sanitized == "jarvis" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid automation id" })),
        )
            .into_response();
    }

    let mut def = match rt.get_agent(&sanitized) {
        Ok(agent) => agent,
        Err(err) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    def.meta.enabled = req.enabled;
    if req.enabled {
        def.meta.archived = false;
        def.meta.archived_at = None;
    }
    let markdown = match def.to_markdown_string() {
        Ok(s) => s,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    let path = PathBuf::from(&rt.cfg.daemon.agents_dir)
        .join(&sanitized)
        .join("AGENT.md");
    if let Err(err) = fs::write(&path, markdown) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("failed to write AGENT.md: {err}") })),
        )
            .into_response();
    }

    if let Err(err) = rt.reload_agents() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("failed to reload agents: {err}") })),
        )
            .into_response();
    }

    match rt.get_automation(&sanitized) {
        Ok(record) => (StatusCode::OK, Json(json!(record))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn archive_automation(
    State(rt): State<Arc<AgentRuntime>>,
    Path(automation_id): Path<String>,
    Json(req): Json<ArchiveAutomationRequest>,
) -> impl IntoResponse {
    let sanitized = sanitize_agent_id(&automation_id);
    if sanitized.is_empty() || sanitized == "jarvis" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid automation id" })),
        )
            .into_response();
    }

    if rt.get_agent(&sanitized).is_err() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("agent `{sanitized}` not found") })),
        )
            .into_response();
    }

    if let Err(err) = rt.archive_automation_on_disk(&sanitized, req.archived) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response();
    }

    match rt.get_automation(&sanitized) {
        Ok(record) => (StatusCode::OK, Json(json!(record))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn delete_automation(
    State(rt): State<Arc<AgentRuntime>>,
    Path(automation_id): Path<String>,
) -> impl IntoResponse {
    let sanitized = sanitize_agent_id(&automation_id);
    if sanitized.is_empty() || sanitized == "jarvis" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid automation id" })),
        )
            .into_response();
    }

    let dir = PathBuf::from(&rt.cfg.daemon.agents_dir).join(&sanitized);
    if dir.exists() {
        if let Err(err) = fs::remove_dir_all(&dir) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("failed to delete automation directory: {err}") })),
            )
                .into_response();
        }
    }

    let _ = rt.reload_agents();
    (
        StatusCode::OK,
        Json(json!({ "deleted": true, "id": sanitized })),
    )
        .into_response()
}

async fn list_threads(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match rt.db.list_threads() {
        Ok(threads) => (StatusCode::OK, Json(json!(threads))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn create_thread(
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
        Ok(thread) => (StatusCode::OK, Json(json!(thread))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn update_thread(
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
            (StatusCode::OK, Json(json!(thread))).into_response()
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

async fn delete_thread(
    State(rt): State<Arc<AgentRuntime>>,
    Path(thread_id): Path<String>,
) -> impl IntoResponse {
    match rt.delete_thread(&thread_id).await {
        Ok(Some(_)) => (
            StatusCode::OK,
            Json(json!({ "deleted": true, "id": thread_id })),
        )
            .into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "deleted": false, "id": thread_id, "error": format!("thread `{thread_id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn list_messages(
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

async fn get_thread_usage(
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

async fn post_message(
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

async fn list_approvals(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<ApprovalQuery>,
) -> impl IntoResponse {
    match rt.db.list_approvals(q.pending_only) {
        Ok(items) => (StatusCode::OK, Json(json!(items))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn decide_approval(
    State(rt): State<Arc<AgentRuntime>>,
    Path(approval_id): Path<String>,
    Json(req): Json<ApprovalDecisionRequest>,
) -> impl IntoResponse {
    let scope = req.resolved_scope();
    match rt
        .resolve_approval(&approval_id, req.approved, scope, req.note)
        .await
    {
        Ok(record) => (StatusCode::OK, Json(json!(record))).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn list_memory(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match rt.db.list_all_memories(200) {
        Ok(records) => (StatusCode::OK, Json(json!(records))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn save_memory(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<SaveMemoryRequest>,
) -> impl IntoResponse {
    let key = req.key.trim();
    if key.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "memory key is required" })),
        )
            .into_response();
    }
    let scope = if req.scope.trim().is_empty() {
        "global"
    } else {
        req.scope.trim()
    };
    match rt.db.upsert_memory_record(scope, key, &req.value) {
        Ok(record) => {
            let _ = rt.kb.upsert_remembered_fact(scope, key, &req.value);
            (StatusCode::OK, Json(json!(record))).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn search_memory(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<SearchMemoryRequest>,
) -> impl IntoResponse {
    let limit = req.limit.clamp(1, 50);
    match rt
        .db
        .search_memories(&req.query, req.scope.as_deref(), limit)
    {
        Ok(entries) => {
            let results: Vec<_> = entries
                .into_iter()
                .map(|entry| {
                    json!({
                        "entry": entry,
                        "score": 1.0,
                        "mode": "lexical",
                    })
                })
                .collect();
            (
                StatusCode::OK,
                Json(json!({
                    "query": req.query,
                    "model": "lexical",
                    "results": results,
                })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn delete_memory(
    State(rt): State<Arc<AgentRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match rt.db.delete_memory(&id) {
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

// ---------------------------------------------------------------------------
// Personal Knowledge Base (LLM Wiki) API
// ---------------------------------------------------------------------------

async fn kb_overview(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match rt.kb.overview() {
        Ok(ov) => (StatusCode::OK, Json(json!(ov))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn kb_read_page(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<KbPageQuery>,
) -> impl IntoResponse {
    match rt.kb.read_page(&q.path) {
        Ok(page) => (StatusCode::OK, Json(json!(page))).into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn kb_write_page(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<SaveKbPageRequest>,
) -> impl IntoResponse {
    match rt
        .kb
        .write_wiki_page(&req.path, &req.content, req.log_note.as_deref())
    {
        Ok(page) => (StatusCode::OK, Json(json!(page))).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn kb_delete_page(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<KbPageQuery>,
) -> impl IntoResponse {
    match rt.kb.delete_page(&q.path) {
        Ok(deleted) => (
            StatusCode::OK,
            Json(json!({ "deleted": deleted, "path": q.path })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn kb_ingest_raw(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<IngestKbRawRequest>,
) -> impl IntoResponse {
    let page = match rt
        .kb
        .ingest_raw_source(&req.title, req.source.as_deref(), &req.content)
    {
        Ok(p) => p,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    let mut run_info: Option<RunRecord> = None;
    if req.compile_with_jarvis {
        let root_dir = rt.kb.root_dir_display();
        let prompt = kb_compile_prompt(&root_dir, &page.path);
        if let Ok(run) = rt
            .trigger_agent_with_fresh_thread(
                "jarvis",
                Some(prompt),
                None,
                Some(true),
                "kb_ingest",
                CorrelationContext::root(),
                false,
                Vec::new(),
            )
            .await
        {
            let _ = rt.db.update_thread_title_preserve_time(
                &run.thread_id,
                &format!("KB Ingest: {}", page.title),
            );
            run_info = Some(run);
        }
    }

    (
        StatusCode::CREATED,
        Json(json!({
            "page": page,
            "run": run_info,
        })),
    )
        .into_response()
}

async fn kb_search(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<SearchKbRequest>,
) -> impl IntoResponse {
    match rt.kb.search(&req.query, req.limit) {
        Ok(results) => (
            StatusCode::OK,
            Json(json!({
                "query": req.query,
                "results": results,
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

async fn kb_lint(
    State(rt): State<Arc<AgentRuntime>>,
    body: Option<Json<LintKbRequest>>,
) -> impl IntoResponse {
    let report = match rt.kb.lint() {
        Ok(r) => r,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    let fix_with_jarvis = body.map(|Json(b)| b.fix_with_jarvis).unwrap_or(false);
    let mut run_info: Option<RunRecord> = None;
    if fix_with_jarvis {
        let root_dir = rt.kb.root_dir_display();
        let report_json = serde_json::to_string_pretty(&report).unwrap_or_default();
        let prompt = format!(
            "Run a Knowledge Base health lint & repair pass on `{root_dir}` following `{root_dir}/SCHEMA.md`.\n\
             Here is the automated structural lint report:\n```json\n{report_json}\n```\n\
             1. Fix broken `[[wikilinks]]` (either fix typos or create useful missing concept pages).\n\
             2. Compile any `uncompiled_raw_sources` into `wiki/` pages without modifying `raw/`.\n\
             3. Cross-link orphan pages where relevant and flag any contradictions across pages.\n\
             4. Refresh `{root_dir}/index.md` and append a `lint` entry to `{root_dir}/log.md`.\n\
             5. Summarize what you fixed."
        );
        if let Ok(run) = rt
            .trigger_agent_with_fresh_thread(
                "jarvis",
                Some(prompt),
                None,
                Some(true),
                "kb_lint",
                CorrelationContext::root(),
                false,
                Vec::new(),
            )
            .await
        {
            let _ = rt
                .db
                .update_thread_title_preserve_time(&run.thread_id, "KB Lint & Repair");
            run_info = Some(run);
        }
    }

    (
        StatusCode::OK,
        Json(json!({
            "report": report,
            "run": run_info,
        })),
    )
        .into_response()
}

async fn kb_query(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<QueryKbRequest>,
) -> impl IntoResponse {
    let q = req.question.trim();
    if q.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "question is required" })),
        )
            .into_response();
    }
    let root_dir = rt.kb.root_dir_display();
    let file_back_instruction = if req.file_back {
        format!(
            "\n4. File the synthesized answer back into `{root_dir}/wiki/syntheses/` as a new linked Markdown page, update `{root_dir}/index.md`, and log it in `{root_dir}/log.md`."
        )
    } else {
        String::new()
    };
    let prompt = format!(
        "Answer this question using my Personal Knowledge Base at `{root_dir}`:\n\n> {q}\n\n\
         Instructions:\n\
         1. Read `{root_dir}/index.md` first to locate relevant pages.\n\
         2. Inspect the relevant `wiki/` (and `raw/` if needed) pages.\n\
         3. Provide a clear, cited synthesis referencing the exact `[[wikilinks]]` you consulted.{file_back_instruction}"
    );
    match rt
        .trigger_agent_with_fresh_thread(
            "jarvis",
            Some(prompt),
            None,
            Some(true),
            "kb_query",
            CorrelationContext::root(),
            false,
            Vec::new(),
        )
        .await
    {
        Ok(run) => {
            let short_q: String = q.chars().take(42).collect();
            let _ = rt
                .db
                .update_thread_title_preserve_time(&run.thread_id, &format!("KB Query: {short_q}"));
            (StatusCode::OK, Json(json!({ "run": run }))).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn kb_rebuild_index(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match rt.kb.rebuild_index() {
        Ok(index_md) => (StatusCode::OK, Json(json!({ "index_md": index_md }))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

/// Shared Jarvis prompt for compiling a freshly ingested `raw/` source into `wiki/` pages.
fn kb_compile_prompt(root_dir: &str, page_path: &str) -> String {
    format!(
        "Ingest and compile the newly added raw source `{page_path}` into my Personal Knowledge Base at `{root_dir}`.\n\
         Follow `{root_dir}/SCHEMA.md`:\n\
         1. Read `{root_dir}/{page_path}` (do NOT modify files in `raw/`).\n\
         2. Read `{root_dir}/index.md` to see existing wiki pages.\n\
         3. Create or update relevant concept/entity/project/preference Markdown pages under `{root_dir}/wiki/` with concise frontmatter (`title`, `summary`, `tags`) and Obsidian-style `[[wikilinks]]`.\n\
         4. Note any contradictions with existing knowledge.\n\
         5. Update `{root_dir}/index.md` and append a dated ingest summary entry to `{root_dir}/log.md`.\n\
         6. Reply with a concise summary of the pages created or updated."
    )
}

// ---------------------------------------------------------------------------
// Compounding Memory: 1-click capture into the Personal Knowledge Base
// ---------------------------------------------------------------------------

async fn capture_to_wiki(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<CaptureToWikiRequest>,
) -> impl IntoResponse {
    let title = req.title.trim();
    if title.is_empty() || req.content.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "title and content are required" })),
        )
            .into_response();
    }

    let source = normalize_opt_string(req.source.clone())
        .or_else(|| {
            req.thread_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|tid| format!("jarvis-thread:{tid}"))
        })
        .unwrap_or_else(|| "quick-capture".to_string());
    let body = build_capture_body(&req);

    let page = match rt.kb.ingest_raw_source(title, Some(&source), &body) {
        Ok(p) => p,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    rt.bus.publish_ephemeral(BusEvent::new(
        "control_plane.kb_updated",
        EventKind::CustomTopic,
        None,
        req.thread_id.clone(),
        None,
        CorrelationContext::root(),
        json!({ "path": page.path, "title": page.title, "source": "capture" }),
    ));

    let mut resp = CaptureToWikiResponse {
        saved_path: page.path.clone(),
        compiled: false,
        compile_thread_id: None,
        compile_run_id: None,
    };

    if req.compile {
        let root_dir = rt.kb.root_dir_display();
        let prompt = kb_compile_prompt(&root_dir, &page.path);
        if let Ok(run) = rt
            .trigger_agent_with_fresh_thread(
                "jarvis",
                Some(prompt),
                None,
                Some(true),
                "kb_capture",
                CorrelationContext::root(),
                false,
                Vec::new(),
            )
            .await
        {
            let _ = rt.db.update_thread_title_preserve_time(
                &run.thread_id,
                &format!("KB Capture: {}", page.title),
            );
            resp.compiled = true;
            resp.compile_thread_id = Some(run.thread_id.clone());
            resp.compile_run_id = Some(run.id.clone());
        }
    }

    (StatusCode::CREATED, Json(json!(resp))).into_response()
}

/// Markdown body for a captured note: optional category/thread provenance followed by the content.
fn build_capture_body(req: &CaptureToWikiRequest) -> String {
    let mut meta_lines: Vec<String> = Vec::new();
    if let Some(cat) = req
        .category
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        meta_lines.push(format!("> **Suggested category:** `{cat}`"));
    }
    if let Some(tid) = req
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        meta_lines.push(format!("> **Captured from Jarvis thread:** `{tid}`"));
    }
    meta_lines.push(format!(
        "> **Captured at:** {}",
        chrono::Utc::now().format("%Y-%m-%d %H:%M UTC")
    ));
    format!("{}\n\n{}", meta_lines.join("  \n"), req.content.trim())
}

// ---------------------------------------------------------------------------
// Today Command Center
// ---------------------------------------------------------------------------

const TODAY_BRIEFING_AGENT_ID: &str = "daily-briefing";
const TODAY_BRIEFING_TRIGGER: &str = "today_briefing";

fn clip_preview(s: &str, max_chars: usize) -> String {
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let mut out: String = collapsed.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

async fn kb_run_librarian(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match rt.trigger_wiki_librarian("manual_librarian").await {
        Ok(resp) => (StatusCode::OK, Json(json!(resp))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

fn trigger_schedule_label(triggers: &[TriggerSpec]) -> String {
    let parts: Vec<String> = triggers
        .iter()
        .filter_map(|t| match t {
            TriggerSpec::Cron { expression } => Some(format!("cron {}", expression.trim())),
            TriggerSpec::Interval { every_secs } => {
                let secs = *every_secs;
                Some(if secs >= 3600 && secs % 3600 == 0 {
                    format!("every {}h", secs / 3600)
                } else if secs >= 60 && secs % 60 == 0 {
                    format!("every {}m", secs / 60)
                } else {
                    format!("every {secs}s")
                })
            }
            TriggerSpec::Event { topic } => Some(format!("on {topic}")),
            TriggerSpec::WatchFolder { path, .. } => {
                let trimmed = path.trim();
                let folder = std::path::Path::new(trimmed)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(trimmed);
                Some(format!("watch · {folder}"))
            }
            TriggerSpec::Once { run_at } => {
                let formatted = chrono::DateTime::parse_from_rfc3339(run_at.trim())
                    .map(|dt| {
                        dt.with_timezone(&chrono::Local)
                            .format("%b %d, %H:%M")
                            .to_string()
                    })
                    .unwrap_or_else(|_| run_at.trim().to_string());
                Some(format!("once · {formatted}"))
            }
            TriggerSpec::Manual => None,
        })
        .collect();
    if parts.is_empty() {
        "manual".to_string()
    } else {
        parts.join(", ")
    }
}

fn run_is_today_briefing(run: &RunRecord) -> bool {
    run.agent_id == TODAY_BRIEFING_AGENT_ID || run.trigger_source == TODAY_BRIEFING_TRIGGER
}

/// Aggregate the Today Command Center snapshot in a single pass over local state.
fn build_today_briefing(rt: &AgentRuntime) -> TodayBriefingResponse {
    let now = chrono::Utc::now();

    let pending_approvals = rt.db.list_approvals(true).unwrap_or_default();
    let pending_clarifications = rt.db.list_clarifications(true).unwrap_or_default();

    let agent_names: HashMap<String, String> = rt
        .agents
        .read()
        .map(|g| {
            g.values()
                .map(|a| (a.meta.id.clone(), a.meta.name.clone()))
                .collect()
        })
        .unwrap_or_default();
    let name_for = |agent_id: &str| -> String {
        agent_names.get(agent_id).cloned().unwrap_or_else(|| {
            if agent_id == "jarvis" {
                "Jarvis".to_string()
            } else {
                agent_id.to_string()
            }
        })
    };

    let all_runs = rt.db.list_runs(500).unwrap_or_default();
    let cutoff_48h = now - chrono::Duration::hours(48);
    let recent_runs: Vec<TodayAutomationRunItem> = all_runs
        .iter()
        .filter(|r| r.started_at >= cutoff_48h)
        .filter(|r| r.agent_id != "jarvis" || r.status == RunStatus::Failed)
        .take(12)
        .map(|r| {
            let raw_summary = if r.status == RunStatus::Failed {
                r.error.clone().unwrap_or_else(|| "Run failed.".to_string())
            } else {
                rt.latest_assistant_message_since(&r.thread_id, Some(r.started_at))
                    .map(|m| m.content)
                    .or_else(|| r.error.clone())
                    .unwrap_or_default()
            };
            TodayAutomationRunItem {
                run_id: r.id.clone(),
                agent_id: r.agent_id.clone(),
                agent_name: name_for(&r.agent_id),
                thread_id: r.thread_id.clone(),
                status: r.status.as_str().to_string(),
                summary: clip_preview(&raw_summary, 240),
                started_at: r.started_at,
                finished_at: r.finished_at,
            }
        })
        .collect();

    let mut upcoming_automations: Vec<TodayUpcomingItem> = rt
        .list_automations()
        .into_iter()
        .filter(|a| a.enabled && !a.archived && a.next_run_at.is_some())
        .map(|a| TodayUpcomingItem {
            schedule_label: trigger_schedule_label(&a.triggers),
            agent_id: a.id,
            agent_name: a.name,
            description: a.description,
            next_run_at: a.next_run_at,
        })
        .collect();
    upcoming_automations.sort_by_key(|u| u.next_run_at);
    upcoming_automations.truncate(8);

    let cutoff_24h = now - chrono::Duration::hours(24);
    let active_swarms: Vec<jarvis_core::SwarmRecord> = rt
        .db
        .list_swarms()
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.status == "active" || s.updated_at >= cutoff_24h)
        .take(6)
        .collect();

    let overview = rt.kb.overview().ok();
    let recent_wiki_pages: Vec<TodayWikiPulseItem> = overview
        .as_ref()
        .map(|ov| {
            ov.wiki_pages
                .iter()
                .take(6)
                .map(|p| TodayWikiPulseItem {
                    path: p.path.clone(),
                    title: p.title.clone(),
                    category: p.category.clone(),
                    summary: p.summary.clone(),
                    updated_at: p.updated_at.clone(),
                })
                .collect()
        })
        .unwrap_or_default();
    let uncompiled_raw_count = rt
        .kb
        .lint()
        .map(|r| r.uncompiled_raw_sources.len())
        .unwrap_or(0);

    let mut latest_briefing = all_runs
        .iter()
        .filter(|r| run_is_today_briefing(r) && r.status == RunStatus::Completed)
        .find_map(|r| {
            rt.latest_assistant_message_since(&r.thread_id, Some(r.started_at))
                .map(|m| TodayBriefingDigest {
                    available: true,
                    thread_id: Some(r.thread_id.clone()),
                    run_id: Some(r.id.clone()),
                    generated_at: r.finished_at.or(Some(m.created_at)),
                    content: Some(m.content),
                })
        })
        .unwrap_or_default();

    if !latest_briefing.available {
        // Fall back to the most recent archived briefing in `raw/`.
        if let Some(raw) = overview.as_ref().and_then(|ov| {
            ov.raw_sources
                .iter()
                .find(|r| r.path.contains(TODAY_BRIEFING_AGENT_ID))
        }) {
            if let Ok(detail) = rt.kb.read_page(&raw.path) {
                latest_briefing = TodayBriefingDigest {
                    available: true,
                    thread_id: None,
                    run_id: None,
                    generated_at: chrono::DateTime::parse_from_rfc3339(&detail.updated_at)
                        .ok()
                        .map(|d| d.with_timezone(&chrono::Utc)),
                    content: Some(detail.content),
                };
            }
        }
    }

    let (pending_tasks, task_summary) = rt
        .db
        .list_tasks(&TaskQueryFilter {
            limit: Some(8),
            ..Default::default()
        })
        .unwrap_or_default();

    let active_missions = rt.db.list_active_missions(20).unwrap_or_default();
    let recent_deliverables = rt.db.list_recent_deliverables(10).unwrap_or_default();

    TodayBriefingResponse {
        generated_at: now,
        pending_approvals,
        pending_clarifications,
        recent_runs,
        upcoming_automations,
        active_swarms,
        active_missions,
        recent_deliverables,
        recent_wiki_pages,
        uncompiled_raw_count,
        latest_briefing,
        pending_tasks,
        task_summary,
    }
}

#[derive(Debug, Default, Deserialize)]
struct TasksQuery {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    overdue_only: bool,
    #[serde(default)]
    no_due_date: bool,
    #[serde(default)]
    due_before: Option<String>,
    #[serde(default)]
    due_after: Option<String>,
    #[serde(default)]
    priority: Option<String>,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    tag: Option<String>,
    #[serde(default)]
    search: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn list_tasks(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<TasksQuery>,
) -> impl IntoResponse {
    let due_before = match q.due_before.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => match parse_task_timestamp(raw) {
            Ok(dt) => Some(dt),
            Err(err) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": format!("invalid due_before: {err}") })),
                )
                    .into_response()
            }
        },
        None => None,
    };
    let due_after = match q.due_after.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => match parse_task_timestamp(raw) {
            Ok(dt) => Some(dt),
            Err(err) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": format!("invalid due_after: {err}") })),
                )
                    .into_response()
            }
        },
        None => None,
    };

    let filter = TaskQueryFilter {
        status: q.status,
        overdue_only: q.overdue_only,
        due_before,
        due_after,
        no_due_date: q.no_due_date,
        priority: q.priority,
        project: q.project,
        tag: q.tag,
        search: q.search,
        limit: q.limit.map(|l| l.clamp(1, 500)),
    };

    match rt.db.list_tasks(&filter) {
        Ok((tasks, summary)) => (
            StatusCode::OK,
            Json(json!({ "summary": summary, "tasks": tasks })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn create_tasks(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<CreateTasksRequest>,
) -> impl IntoResponse {
    let items = req.into_items();
    if items.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "at least one task item is required" })),
        )
            .into_response();
    }

    let mut created = Vec::with_capacity(items.len());
    for item in &items {
        match rt.db.create_task(item) {
            Ok(record) => created.push(record),
            Err(err) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": err.to_string() })),
                )
                    .into_response()
            }
        }
    }

    let _ = rt.bus.publish(BusEvent::new(
        "task.created",
        EventKind::TaskUpdated,
        None,
        None,
        None,
        CorrelationContext::root(),
        json!({ "action": "created", "count": created.len(), "tasks": &created }),
    ));

    (StatusCode::OK, Json(json!({ "created": created }))).into_response()
}

async fn update_task(
    State(rt): State<Arc<AgentRuntime>>,
    Path(id): Path<String>,
    Json(patch): Json<UpdateTaskRequest>,
) -> impl IntoResponse {
    match rt.db.update_task(&id, &patch) {
        Ok(Some(updated)) => {
            let _ = rt.bus.publish(BusEvent::new(
                format!("task.{}.updated", updated.id),
                EventKind::TaskUpdated,
                None,
                updated.source_thread_id.clone(),
                None,
                CorrelationContext::root(),
                json!({ "action": "updated", "task": &updated }),
            ));
            (StatusCode::OK, Json(json!(updated))).into_response()
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("task `{id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn delete_task(
    State(rt): State<Arc<AgentRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match rt.db.delete_task(&id) {
        Ok(true) => {
            let _ = rt.bus.publish(BusEvent::new(
                format!("task.{id}.deleted"),
                EventKind::TaskUpdated,
                None,
                None,
                None,
                CorrelationContext::root(),
                json!({ "action": "deleted", "id": id }),
            ));
            (StatusCode::OK, Json(json!({ "deleted": true, "id": id }))).into_response()
        }
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("task `{id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn get_today_briefing(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    let snapshot = build_today_briefing(&rt);
    (StatusCode::OK, Json(json!(snapshot))).into_response()
}

async fn generate_today_briefing(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    let has_briefing_agent = rt.get_agent(TODAY_BRIEFING_AGENT_ID).is_ok();
    let (agent_id, prompt) = if has_briefing_agent {
        (TODAY_BRIEFING_AGENT_ID, None)
    } else {
        let root_dir = rt.kb.root_dir_display();
        (
            "jarvis",
            Some(format!(
                "Prepare my concise morning briefing for today.\n\
                 1. Read `{root_dir}/index.md` and skim the most relevant/recent pages in my Personal Knowledge Base (`{root_dir}/wiki/`, recent `{root_dir}/raw/` notes).\n\
                 2. Use `jarvis_list_tasks` to summarize overdue and due-today tasks (plus top-priority open items).\n\
                 3. Use `jarvis_review_traces` / `jarvis_list_threads` (if available) to review automation runs from the last 24–48h, highlighting failures.\n\
                 4. Use `jarvis_list_pending_gates` to surface pending approvals or questions waiting on me.\n\
                 Reply in Markdown with sections: **Top Priorities**, **Tasks & Deadlines**, **Automation Activity**, **Needs Your Attention**, **From Your Knowledge Base**. Keep it under 300 words."
            )),
        )
    };

    match rt
        .trigger_agent_with_fresh_thread(
            agent_id,
            prompt,
            None,
            Some(true),
            TODAY_BRIEFING_TRIGGER,
            CorrelationContext::root(),
            false,
            Vec::new(),
        )
        .await
    {
        Ok(run) => {
            let stamp = chrono::Local::now().format("%b %d");
            let _ = rt
                .db
                .update_thread_title_preserve_time(&run.thread_id, &format!("Today Briefing · {stamp}"));
            let thread_id = run.thread_id.clone();
            (
                StatusCode::OK,
                Json(json!({ "run": run, "thread_id": thread_id })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

// ---------------------------------------------------------------------------
// Standard mcp.json MCP Server Management & Live Connection Probing
// ---------------------------------------------------------------------------

fn request_to_mcp_config(req: UpsertMcpServerRequest) -> McpServerConfig {
    McpServerConfig {
        name: req.name,
        transport_type: req.transport_type,
        command: req.command,
        args: req.args,
        url: req.url,
        headers: req.headers,
        env: req.env,
        cwd: req.cwd,
        tools: req.tools,
        timeout_ms: req.timeout_ms,
        description: req.description,
        category: req.category,
        enabled: req.enabled,
    }
}

async fn list_integrations(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    let items: Vec<_> = rt
        .mcp_store
        .list()
        .iter()
        .map(|srv| rt.mcp_store.server_to_api_json(srv))
        .collect();
    Json(items)
}

async fn get_mcp_config(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match rt.mcp_store.raw_json() {
        Ok(raw) => (
            StatusCode::OK,
            Json(json!({
                "path": rt.mcp_store.config_path_display(),
                "raw": raw,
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

async fn save_mcp_config(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<SaveMcpConfigRequest>,
) -> impl IntoResponse {
    match rt.mcp_store.replace_from_raw_json(&req.raw) {
        Ok(list) => {
            let items: Vec<_> = list
                .iter()
                .map(|srv| rt.mcp_store.server_to_api_json(srv))
                .collect();
            (
                StatusCode::OK,
                Json(json!({
                    "path": rt.mcp_store.config_path_display(),
                    "servers": items,
                })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn create_mcp_integration(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<UpsertMcpServerRequest>,
) -> impl IntoResponse {
    let cfg = request_to_mcp_config(req);
    match rt.mcp_store.add_server(cfg) {
        Ok(added) => (
            StatusCode::CREATED,
            Json(rt.mcp_store.server_to_api_json(&added)),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn update_mcp_integration(
    State(rt): State<Arc<AgentRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<UpsertMcpServerRequest>,
) -> impl IntoResponse {
    let cfg = request_to_mcp_config(req);
    match rt.mcp_store.update_server(&id, cfg) {
        Ok(updated) => (
            StatusCode::OK,
            Json(rt.mcp_store.server_to_api_json(&updated)),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn toggle_mcp_integration(
    State(rt): State<Arc<AgentRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<ToggleMcpRequest>,
) -> impl IntoResponse {
    match rt.toggle_mcp_server(&id, req.enabled) {
        Ok(Some(updated)) => (
            StatusCode::OK,
            Json(rt.mcp_store.server_to_api_json(&updated)),
        )
            .into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("MCP server `{id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn delete_mcp_integration(
    State(rt): State<Arc<AgentRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match rt.mcp_store.delete_server(&id) {
        Ok(true) => (
            StatusCode::OK,
            Json(json!({ "deleted": true, "id": id })),
        )
            .into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("MCP server `{id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn check_mcp_integration(
    State(rt): State<Arc<AgentRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let Some(srv) = rt.mcp_store.get(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("MCP server `{id}` not found") })),
        )
            .into_response();
    };

    let is_playwright = srv.name.eq_ignore_ascii_case("playwright")
        || srv.args.iter().any(|a| a.contains("@playwright/mcp"));
    let cdp = if is_playwright {
        let status = rt.browser.status().await;
        if status.running {
            Some(status.cdp_endpoint)
        } else {
            None
        }
    } else {
        None
    };

    let probe = probe_mcp_server_with_secrets(&srv, cdp, Some(&rt.secrets)).await;
    rt.mcp_store.record_probe(&id, probe);

    (StatusCode::OK, Json(rt.mcp_store.server_to_api_json(&srv))).into_response()
}

// ---------------------------------------------------------------------------
// Workflow Traces & Orphan Cleanup
// ---------------------------------------------------------------------------

fn derive_event_trace_title(events: &[BusEvent], agent_name: &str) -> String {
    let Some(first) = events.first() else {
        return format!("{agent_name} · Event");
    };
    let has_run_events = events.iter().any(|e| {
        matches!(
            e.kind,
            jarvis_core::EventKind::AgentRunStarted
                | jarvis_core::EventKind::AgentRunCompleted
                | jarvis_core::EventKind::AgentRunFailed
                | jarvis_core::EventKind::AgentRunCanceled
        )
    });
    if has_run_events {
        return format!("{agent_name} · Archived thread run");
    }
    match first.kind {
        jarvis_core::EventKind::ApprovalDecided => {
            let tool = first
                .payload
                .get("tool_name")
                .and_then(|v| v.as_str())
                .unwrap_or("tool");
            let approved = first
                .payload
                .get("approved")
                .and_then(|v| v.as_bool());
            let verdict = match approved {
                Some(true) => "Approved",
                Some(false) => "Rejected",
                None => "Approval decided",
            };
            format!("{agent_name} · {verdict} `{tool}`")
        }
        jarvis_core::EventKind::ApprovalRequested => {
            format!("{agent_name} · Approval requested")
        }
        jarvis_core::EventKind::ClarificationRequested => {
            format!("{agent_name} · Clarification requested")
        }
        jarvis_core::EventKind::ClarificationAnswered => {
            format!("{agent_name} · Clarification answered")
        }
        jarvis_core::EventKind::InboxEventReceived => {
            format!("{agent_name} · Inbox ({})", first.topic)
        }
        _ => format!("{agent_name} · {}", first.topic),
    }
}

fn derive_trace_status(runs: &[RunRecord], events: &[BusEvent]) -> String {
    if !runs.is_empty() {
        if runs.iter().any(|r| r.status == RunStatus::Failed) {
            return "failed".to_string();
        }
        if runs.iter().any(|r| r.status == RunStatus::Running) {
            return "running".to_string();
        }
        if runs.iter().any(|r| r.status == RunStatus::WaitingApproval) {
            return "waiting_approval".to_string();
        }
        if runs.iter().any(|r| r.status == RunStatus::WaitingInput) {
            return "waiting_input".to_string();
        }
        if runs.iter().any(|r| r.status == RunStatus::WaitingAuth) {
            return "waiting_auth".to_string();
        }
        if runs.iter().any(|r| r.status == RunStatus::Canceled) {
            return "canceled".to_string();
        }
        return "completed".to_string();
    }
    if events
        .iter()
        .any(|e| matches!(e.kind, jarvis_core::EventKind::AgentRunFailed))
    {
        return "failed".to_string();
    }
    if events
        .iter()
        .any(|e| matches!(e.kind, jarvis_core::EventKind::AgentRunCanceled))
    {
        return "canceled".to_string();
    }
    if events.iter().any(|e| {
        matches!(e.kind, jarvis_core::EventKind::ApprovalDecided)
            && e.payload.get("approved").and_then(|v| v.as_bool()) == Some(false)
    }) {
        return "canceled".to_string();
    }
    "completed".to_string()
}

async fn list_traces(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    let runs = rt.db.list_runs(150).unwrap_or_default();
    let events = rt.db.list_events(300).unwrap_or_default();
    let thread_titles = rt.db.list_thread_titles_map().unwrap_or_default();
    let agent_names: HashMap<String, String> = rt
        .list_agent_summaries()
        .into_iter()
        .map(|a| (a.id, a.name))
        .collect();

    // Map run_id -> correlation_id so historical detached events (e.g. approval_decided)
    // stitch cleanly onto their real run's trace instead of appearing as orphan traces.
    let mut run_to_corr: HashMap<String, String> = HashMap::new();
    let mut grouped: HashMap<String, (Vec<RunRecord>, Vec<BusEvent>)> = HashMap::new();
    for run in runs {
        run_to_corr.insert(run.id.clone(), run.correlation_id.clone());
        grouped
            .entry(run.correlation_id.clone())
            .or_insert_with(|| (Vec::new(), Vec::new()))
            .0
            .push(run);
    }
    for ev in events {
        let target_corr = ev
            .run_id
            .as_deref()
            .and_then(|rid| run_to_corr.get(rid))
            .cloned()
            .unwrap_or_else(|| ev.correlation.correlation_id.clone());
        grouped
            .entry(target_corr)
            .or_insert_with(|| (Vec::new(), Vec::new()))
            .1
            .push(ev);
    }

    let mut traces: Vec<CorrelationTrace> = grouped
        .into_iter()
        .map(|(correlation_id, (mut c_runs, mut c_events))| {
            c_runs.sort_by_key(|r| r.started_at);
            c_events.sort_by_key(|e| e.created_at);

            let max_hop = c_runs
                .iter()
                .map(|r| r.hop_count)
                .chain(c_events.iter().map(|e| e.correlation.hop_count))
                .max()
                .unwrap_or(0);

            let started_dt = c_runs
                .first()
                .map(|r| r.started_at)
                .into_iter()
                .chain(c_events.first().map(|e| e.created_at))
                .min();
            let started_at = started_dt.map(|dt| dt.to_rfc3339()).unwrap_or_default();

            let duration_ms = if !c_runs.is_empty() {
                let start = c_runs.iter().map(|r| r.started_at).min();
                let end = c_runs.iter().filter_map(|r| r.finished_at).max();
                match (start, end) {
                    (Some(s), Some(e)) => Some((e - s).num_milliseconds().max(0) as u64),
                    _ => None,
                }
            } else {
                None
            };

            let agent_id = c_runs
                .first()
                .map(|r| r.agent_id.clone())
                .or_else(|| c_events.iter().find_map(|e| e.agent_id.clone()))
                .unwrap_or_else(|| "system".to_string());
            let agent_name = agent_names
                .get(&agent_id)
                .cloned()
                .unwrap_or_else(|| agent_id.clone());

            let thread_id = c_runs
                .first()
                .map(|r| r.thread_id.clone())
                .or_else(|| {
                    c_events
                        .iter()
                        .find_map(|e| e.thread_id.clone())
                        .filter(|tid| thread_titles.contains_key(tid))
                });

            let title = if let Some(ref tid) = thread_id {
                if let Some(t_title) = thread_titles.get(tid) {
                    if t_title.eq_ignore_ascii_case(&agent_name) {
                        format!("{agent_name} · {}", c_runs.first().map(|r| r.trigger_source.as_str()).unwrap_or("run"))
                    } else {
                        t_title.clone()
                    }
                } else {
                    derive_event_trace_title(&c_events, &agent_name)
                }
            } else if let Some(first_run) = c_runs.first() {
                format!("{agent_name} · {}", first_run.trigger_source)
            } else {
                derive_event_trace_title(&c_events, &agent_name)
            };

            let status = derive_trace_status(&c_runs, &c_events);
            let run_count = c_runs.len();
            let has_runs = run_count > 0;
            let dry_run = c_runs.iter().any(|r| r.dry_run);
            let usage = merge_run_usages(&c_runs);

            CorrelationTrace {
                correlation_id,
                title,
                agent_id,
                agent_name,
                status,
                has_runs,
                dry_run,
                thread_id,
                duration_ms,
                usage,
                started_at,
                max_hop,
                run_count,
                runs: c_runs,
                events: c_events,
            }
        })
        .collect();

    traces.sort_by(|a, b| b.started_at.cmp(&a.started_at));
    traces.truncate(60);

    Json(traces)
}

fn merge_run_usages(runs: &[RunRecord]) -> Option<jarvis_core::UsageSummary> {
    let mut merged = jarvis_core::UsageSummary::default();
    let mut has_any = false;
    let mut premium_sum = 0.0_f64;
    let mut has_premium = false;
    let mut ai_credits_sum = 0.0_f64;
    let mut any_ai_credits = false;
    let mut all_ai_credits_complete = true;
    let mut by_model: HashMap<(String, bool), jarvis_core::ModelUsageBreakdown> = HashMap::new();

    for run in runs {
        let Some(ref u) = run.usage else {
            continue;
        };
        if u.calls == 0 {
            continue;
        }
        has_any = true;
        merged.calls = merged.calls.saturating_add(u.calls);
        merged.input_tokens = merged.input_tokens.saturating_add(u.input_tokens);
        merged.output_tokens = merged.output_tokens.saturating_add(u.output_tokens);
        merged.cache_read_tokens = merged.cache_read_tokens.saturating_add(u.cache_read_tokens);
        merged.cache_write_tokens = merged.cache_write_tokens.saturating_add(u.cache_write_tokens);
        merged.reasoning_tokens = merged.reasoning_tokens.saturating_add(u.reasoning_tokens);
        merged.total_tokens = merged.total_tokens.saturating_add(u.total_tokens);
        merged.subagent_tokens = merged.subagent_tokens.saturating_add(u.subagent_tokens);
        merged.subagent_calls = merged.subagent_calls.saturating_add(u.subagent_calls);
        merged.has_byok |= u.has_byok;
        merged.has_copilot |= u.has_copilot;

        if let Some(p) = u.premium_requests {
            premium_sum += p;
            has_premium = true;
        }
        if let Some(c) = u.ai_credits {
            ai_credits_sum += c;
            any_ai_credits = true;
            if u.ai_credits_status.as_deref() != Some("complete") {
                all_ai_credits_complete = false;
            }
        } else {
            all_ai_credits_complete = false;
        }

        for m in &u.by_model {
            let entry = by_model
                .entry((m.model.clone(), m.is_byok))
                .or_insert_with(|| jarvis_core::ModelUsageBreakdown {
                    model: m.model.clone(),
                    is_byok: m.is_byok,
                    ..Default::default()
                });
            entry.calls = entry.calls.saturating_add(m.calls);
            entry.input_tokens = entry.input_tokens.saturating_add(m.input_tokens);
            entry.output_tokens = entry.output_tokens.saturating_add(m.output_tokens);
            entry.cache_read_tokens = entry.cache_read_tokens.saturating_add(m.cache_read_tokens);
            entry.cache_write_tokens = entry.cache_write_tokens.saturating_add(m.cache_write_tokens);
            entry.reasoning_tokens = entry.reasoning_tokens.saturating_add(m.reasoning_tokens);
            entry.total_tokens = entry.total_tokens.saturating_add(m.total_tokens);
            if let Some(p) = m.premium_requests {
                entry.premium_requests = Some(entry.premium_requests.unwrap_or(0.0) + p);
            }
            if let Some(c) = m.ai_credits {
                entry.ai_credits = Some(entry.ai_credits.unwrap_or(0.0) + c);
            }
        }
    }

    if !has_any {
        return None;
    }

    merged.premium_requests = has_premium.then_some(premium_sum);
    if any_ai_credits {
        merged.ai_credits = Some(ai_credits_sum);
        merged.ai_credits_status = Some(
            if all_ai_credits_complete && !merged.has_byok {
                "complete"
            } else {
                "partial"
            }
            .to_string(),
        );
    } else {
        merged.ai_credits_status = Some("unavailable".to_string());
    }

    let mut models: Vec<jarvis_core::ModelUsageBreakdown> = by_model.into_values().collect();
    models.sort_by(|a, b| {
        b.total_tokens
            .cmp(&a.total_tokens)
            .then_with(|| a.model.cmp(&b.model))
    });
    merged.by_model = models;
    Some(merged)
}

async fn cleanup_orphaned_traces(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match rt.db.cleanup_orphaned_events() {
        Ok(deleted_events) => (
            StatusCode::OK,
            Json(json!({ "deleted_events": deleted_events })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn replay_run(
    State(rt): State<Arc<AgentRuntime>>,
    Path(run_id): Path<String>,
    body: Option<Json<ReplayRunRequest>>,
) -> impl IntoResponse {
    let dry_run = body.map(|Json(r)| r.dry_run).unwrap_or(true);
    match rt.replay_run(&run_id, dry_run).await {
        Ok(run) => (StatusCode::OK, Json(json!(run))).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn list_clarifications(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<ApprovalQuery>,
) -> impl IntoResponse {
    match rt.db.list_clarifications(q.pending_only) {
        Ok(items) => (StatusCode::OK, Json(json!(items))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn answer_clarification(
    State(rt): State<Arc<AgentRuntime>>,
    Path(clarification_id): Path<String>,
    Json(req): Json<AnswerClarificationRequest>,
) -> impl IntoResponse {
    match rt
        .resolve_clarification(&clarification_id, req.answer, req.remember, req.dismissed)
        .await
    {
        Ok((clarification, memory_key)) => (
            StatusCode::OK,
            Json(json!({
                "clarification": clarification,
                "memory_key": memory_key,
                "resumed_run": serde_json::Value::Null,
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn list_rules() -> impl IntoResponse {
    Json(json!([]))
}

async fn list_a2a_tasks() -> impl IntoResponse {
    Json(json!([]))
}

async fn list_a2a_agents(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    let cards: Vec<_> = rt
        .list_agent_summaries()
        .into_iter()
        .map(|agent| {
            json!({
                "id": agent.id,
                "name": agent.name,
                "description": agent.description,
                "version": agent.version,
                "protocolVersion": "a2a/1.0",
                "url": format!("http://{}/api/agents/{}/trigger", rt.cfg.daemon.bind_addr, agent.id),
                "capabilities": {
                    "streaming": false,
                    "pushNotifications": false,
                    "stateTransitionHistory": true,
                },
                "skills": agent.tools.iter().map(|t| json!({
                    "id": t,
                    "name": t,
                    "description": format!("Jarvis tool `{t}`"),
                    "tags": [agent.id],
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    Json(cards)
}

#[derive(Debug, Deserialize)]
struct UsageSummaryQuery {
    #[serde(default)]
    range: Option<String>,
}

#[derive(Debug, Deserialize)]
struct UsageQuotaQuery {
    #[serde(default)]
    refresh: Option<bool>,
}

async fn get_global_usage(
    State(rt): State<Arc<AgentRuntime>>,
    Query(query): Query<UsageSummaryQuery>,
) -> impl IntoResponse {
    let range = query.range.as_deref().unwrap_or("7d");
    let agent_names: HashMap<String, String> = rt
        .list_agent_summaries()
        .into_iter()
        .map(|a| (a.id, a.name))
        .collect();
    match rt.db.get_global_usage(range, &agent_names) {
        Ok(resp) => (StatusCode::OK, Json(json!(resp))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn get_usage_quota(
    State(rt): State<Arc<AgentRuntime>>,
    Query(query): Query<UsageQuotaQuery>,
) -> impl IntoResponse {
    let force_refresh = query.refresh.unwrap_or(false);
    let quota = rt.get_account_quota(force_refresh).await;
    (StatusCode::OK, Json(json!(quota))).into_response()
}

async fn get_metrics(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    let runs = rt.db.list_runs(500).unwrap_or_default();
    let approvals = rt.db.list_approvals(false).unwrap_or_default();
    let wiki_pages = rt
        .kb
        .overview()
        .map(|o| o.stats.wiki_count)
        .unwrap_or(0);
    let semantic_memories = wiki_pages + rt.db.count_memories().unwrap_or(0);
    let dry_runs = runs.iter().filter(|r| r.dry_run).count();
    let agent_names: HashMap<String, String> = rt
        .list_agent_summaries()
        .into_iter()
        .map(|a| (a.id, a.name))
        .collect();

    let total_runs = runs.len();
    let mut completed = 0usize;
    let mut failed = 0usize;
    let mut waiting_approval = 0usize;
    let mut total_duration_ms = 0i64;
    let mut finished_count = 0usize;

    // (total, completed, failed, total_steps)
    let mut per_agent_acc: HashMap<String, (usize, usize, usize, usize)> = HashMap::new();

    for run in &runs {
        let entry = per_agent_acc
            .entry(run.agent_id.clone())
            .or_insert((0, 0, 0, 0));
        entry.0 += 1;
        entry.3 += run.steps_taken;

        match run.status {
            RunStatus::Completed => {
                completed += 1;
                entry.1 += 1;
            }
            RunStatus::Failed => {
                failed += 1;
                entry.2 += 1;
            }
            RunStatus::WaitingApproval => {
                waiting_approval += 1;
            }
            _ => {}
        }

        if let Some(fin) = run.finished_at {
            let ms = (fin - run.started_at).num_milliseconds().max(0);
            total_duration_ms += ms;
            finished_count += 1;
        }
    }

    let avg_duration_ms = if finished_count > 0 {
        (total_duration_ms as f64 / finished_count as f64).round() as u64
    } else {
        0
    };

    let mut approved_count = 0usize;
    let mut decided_approvals = 0usize;
    for app in &approvals {
        match app.status {
            ApprovalStatus::Approved => {
                approved_count += 1;
                decided_approvals += 1;
            }
            ApprovalStatus::Rejected => {
                decided_approvals += 1;
            }
            _ => {}
        }
    }

    let approval_rate_pct = if decided_approvals > 0 {
        Some(((approved_count as f64 / decided_approvals as f64) * 1000.0).round() / 10.0)
    } else {
        None
    };

    let mut per_agent: Vec<_> = per_agent_acc
        .into_iter()
        .map(|(agent_id, (total, comp, fail, total_steps))| {
            let avg_steps = if total > 0 {
                ((total_steps as f64 / total as f64) * 10.0).round() / 10.0
            } else {
                0.0
            };
            let name = agent_names
                .get(&agent_id)
                .cloned()
                .unwrap_or_else(|| agent_id.clone());
            json!({
                "agent_id": agent_id,
                "name": name,
                "total_runs": total,
                "completed": comp,
                "failed": fail,
                "avg_steps": avg_steps,
            })
        })
        .collect();
    per_agent.sort_by(|a, b| {
        b.get("total_runs")
            .and_then(|v| v.as_u64())
            .cmp(&a.get("total_runs").and_then(|v| v.as_u64()))
    });

    Json(json!({
        "total_runs": total_runs,
        "completed": completed,
        "failed": failed,
        "waiting_approval": waiting_approval,
        "dry_runs": dry_runs,
        "avg_duration_ms": avg_duration_ms,
        "approval_rate_pct": approval_rate_pct,
        "decided_approvals": decided_approvals,
        "semantic_memories": semantic_memories,
        "active_standing_rules": 0,
        "per_agent": per_agent,
    }))
}

async fn list_events(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match rt.db.list_events(100) {
        Ok(events) => (StatusCode::OK, Json(json!(events))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn list_automation_events(
    State(rt): State<Arc<AgentRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let agent = match rt.get_agent(&id) {
        Ok(agent) => agent,
        Err(_) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": format!("automation `{id}` not found") })),
            )
                .into_response();
        }
    };

    let mut patterns: Vec<String> = Vec::new();
    let mut has_watch_folder = false;
    for trigger in &agent.meta.triggers {
        match trigger {
            TriggerSpec::Event { topic } => {
                let trimmed = topic.trim();
                if !trimmed.is_empty() {
                    patterns.push(trimmed.to_string());
                }
            }
            TriggerSpec::WatchFolder { .. } => {
                has_watch_folder = true;
            }
            _ => {}
        }
    }
    if has_watch_folder {
        patterns.push(format!("watch.{}", agent.meta.id));
    }

    if patterns.is_empty() {
        return (
            StatusCode::OK,
            Json(json!({ "events": Vec::<BusEvent>::new() })),
        )
            .into_response();
    }

    match rt.db.list_events(250) {
        Ok(events) => {
            let matched: Vec<BusEvent> = events
                .into_iter()
                .filter(|ev| patterns.iter().any(|pat| event_topic_matches(pat, &ev.topic)))
                .take(10)
                .collect();
            (StatusCode::OK, Json(json!({ "events": matched }))).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn get_event_recipes(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    let bind_addr = rt.cfg.daemon.bind_addr.clone();
    let base = format!("http://{bind_addr}");
    let inbox_secret_required = rt.secrets.is_configured(&rt.cfg.security.inbox_secret_env);

    let recipes = vec![
        WebhookRecipeItem {
            id: "power-automate-outlook".to_string(),
            label: "Power Automate · Outlook Email".to_string(),
            source: "outlook".to_string(),
            topic_pattern: "inbox.outlook.*".to_string(),
            url: format!("{base}/api/inbox/outlook"),
            sample_payload: json!({
                "event_type": "email_received",
                "sender": "alice@contoso.com",
                "title": "Q4 Launch Plan",
                "message": "Please review the attached launch checklist before 4pm.",
                "metadata": { "importance": "high" }
            }),
        },
        WebhookRecipeItem {
            id: "jira-webhook".to_string(),
            label: "Jira · Issue Assigned / Commented".to_string(),
            source: "jira".to_string(),
            topic_pattern: "inbox.jira.*".to_string(),
            url: format!("{base}/api/inbox/jira"),
            sample_payload: json!({
                "external_id": "PROJ-142",
                "event_type": "issue_assigned",
                "sender": "jira-bot",
                "title": "PROJ-142: Fix retry backoff",
                "message": "Issue PROJ-142 was assigned to you."
            }),
        },
        WebhookRecipeItem {
            id: "github-webhook".to_string(),
            label: "GitHub · PR Review / Mention".to_string(),
            source: "github".to_string(),
            topic_pattern: "inbox.github.*".to_string(),
            url: format!("{base}/api/inbox/github"),
            sample_payload: json!({
                "external_id": "org/repo#42",
                "event_type": "pr_review_requested",
                "sender": "octocat",
                "title": "PR #42: Add watch-folder trigger",
                "message": "Review requested on org/repo#42."
            }),
        },
        WebhookRecipeItem {
            id: "custom-webhook".to_string(),
            label: "Custom Webhook · Any External System".to_string(),
            source: "custom".to_string(),
            topic_pattern: "inbox.custom.*".to_string(),
            url: format!("{base}/api/inbox/custom"),
            sample_payload: json!({
                "event_type": "alert",
                "sender": "monitoring",
                "title": "Build Pipeline Alert",
                "message": "Nightly build finished with 0 warnings."
            }),
        },
    ];

    let mut active_event_agents: Vec<String> = Vec::new();
    let mut active_watch_agents: Vec<String> = Vec::new();
    if let Ok(guard) = rt.agents.read() {
        for agent in guard.values() {
            if !agent.meta.enabled || agent.meta.archived {
                continue;
            }
            if agent
                .meta
                .triggers
                .iter()
                .any(|t| matches!(t, TriggerSpec::Event { .. }))
            {
                active_event_agents.push(agent.meta.id.clone());
            }
            if agent
                .meta
                .triggers
                .iter()
                .any(|t| matches!(t, TriggerSpec::WatchFolder { .. }))
            {
                active_watch_agents.push(agent.meta.id.clone());
            }
        }
    }
    active_event_agents.sort();
    active_watch_agents.sort();

    Json(EventRecipesResponse {
        bind_addr,
        inbox_secret_required,
        inbox_secret_header: "X-Jarvis-Inbox-Secret".to_string(),
        recipes,
        active_event_agents,
        active_watch_agents,
    })
}

async fn publish_test_event(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<TestEventRequest>,
) -> impl IntoResponse {
    let topic = req.topic.trim().to_string();
    if topic.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "event topic cannot be empty" })),
        )
            .into_response();
    }

    let mut matched_agents: Vec<String> = Vec::new();
    if let Ok(guard) = rt.agents.read() {
        for agent in guard.values() {
            if !agent.meta.enabled || agent.meta.archived {
                continue;
            }
            let matched = agent.meta.triggers.iter().any(|t| match t {
                TriggerSpec::Event { topic: pat } => event_topic_matches(pat, &topic),
                _ => false,
            });
            if matched {
                matched_agents.push(agent.meta.id.clone());
            }
        }
    }
    matched_agents.sort();

    let payload = if req.payload.is_null() {
        json!({
            "synthetic": true,
            "source": req.source.unwrap_or_else(|| "test_event".to_string()),
        })
    } else if let Some(source) = req.source.filter(|s| !s.trim().is_empty()) {
        json!({
            "synthetic": true,
            "source": source,
            "data": req.payload,
        })
    } else {
        req.payload
    };

    let event = BusEvent::new(
        topic.clone(),
        EventKind::InboxEventReceived,
        None,
        None,
        None,
        CorrelationContext::root(),
        payload,
    );
    let event_id = event.id.clone();
    if let Err(err) = rt.bus.publish(event) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response();
    }

    (
        StatusCode::OK,
        Json(json!(TestEventResponse {
            published: true,
            event_id,
            topic,
            matched_agents,
        })),
    )
        .into_response()
}

async fn list_runs(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match rt.db.list_runs(50) {
        Ok(runs) => (StatusCode::OK, Json(json!(runs))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(rt): State<Arc<AgentRuntime>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws(socket, rt))
}

async fn handle_ws(socket: WebSocket, rt: Arc<AgentRuntime>) {
    let (mut sender, mut receiver) = socket.split();
    let mut bus_rx = rt.bus.subscribe();

    let forward_task = tokio::spawn(async move {
        while let Ok(event) = bus_rx.recv().await {
            if let Ok(text) = serde_json::to_string(&event) {
                if sender.send(Message::Text(text)).await.is_err() {
                    break;
                }
            }
        }
    });

    while let Some(Ok(msg)) = receiver.next().await {
        if matches!(msg, Message::Close(_)) {
            break;
        }
    }

    forward_task.abort();
}

async fn cancel_run(
    State(rt): State<Arc<AgentRuntime>>,
    Path(run_id): Path<String>,
    body: Option<Json<CancelRunRequest>>,
) -> impl IntoResponse {
    let reason = body.and_then(|Json(r)| r.reason);
    let canceled_run_ids = rt.cancel_run(&run_id, reason);
    (
        StatusCode::OK,
        Json(json!({
            "run_id": run_id,
            "status": "canceled",
            "canceled_run_ids": canceled_run_ids,
            "canceled_task_ids": [],
        })),
    )
}

async fn cancel_thread_runs(
    State(rt): State<Arc<AgentRuntime>>,
    Path(thread_id): Path<String>,
    body: Option<Json<CancelRunRequest>>,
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

fn sanitize_agent_id(raw: &str) -> String {
    raw.trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_' || *c == '-')
        .collect()
}

fn derive_agent_id(description: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in description.to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 28 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "custom-agent".to_string()
    } else {
        trimmed
    }
}

fn strip_code_fences(raw: &str) -> String {
    let trimmed = raw.trim();
    let unfenced = if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = match rest.find('\n') {
            Some(idx) => &rest[idx + 1..],
            None => rest,
        };
        let without_end = after_lang.strip_suffix("```").unwrap_or(after_lang);
        without_end.trim()
    } else if let Some(fence_start) = trimmed.find("```") {
        let after_open = &trimmed[fence_start + 3..];
        let body_start = match after_open.find('\n') {
            Some(idx) => &after_open[idx + 1..],
            None => after_open,
        };
        let body = match body_start.rfind("```") {
            Some(end_idx) => &body_start[..end_idx],
            None => body_start,
        };
        if body.trim_start().starts_with("---") {
            body.trim()
        } else {
            trimmed
        }
    } else {
        trimmed
    };

    if unfenced.starts_with("---") {
        return unfenced.to_string();
    }
    if let Some(pos) = unfenced.find("\n---\n") {
        return unfenced[pos + 1..].trim().to_string();
    }
    if let Some(pos) = unfenced.find("\r\n---\r\n") {
        return unfenced[pos + 2..].trim().to_string();
    }
    unfenced.to_string()
}

// ---------------------------------------------------------------------------
// Multi-Agent Swarm REST Endpoints
// ---------------------------------------------------------------------------

async fn list_swarms(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match rt.db.list_swarms() {
        Ok(swarms) => (StatusCode::OK, Json(json!(swarms))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn create_swarm(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<CreateSwarmRequest>,
) -> impl IntoResponse {
    match crate::swarm::create_swarm(&rt, req).await {
        Ok(detail) => (StatusCode::OK, Json(json!(detail))).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn get_swarm(
    State(rt): State<Arc<AgentRuntime>>,
    Path(swarm_id): Path<String>,
) -> impl IntoResponse {
    match crate::swarm::get_swarm_detail(&rt, &swarm_id) {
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

async fn update_swarm_status(
    State(rt): State<Arc<AgentRuntime>>,
    Path(swarm_id): Path<String>,
    Json(req): Json<UpdateSwarmStatusRequest>,
) -> impl IntoResponse {
    match crate::swarm::update_swarm_status(&rt, &swarm_id, &req.status).await {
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

async fn stop_swarm(
    State(rt): State<Arc<AgentRuntime>>,
    Path(swarm_id): Path<String>,
    req: Option<Json<StopSwarmRequest>>,
) -> impl IntoResponse {
    let payload = req.map(|Json(r)| r).unwrap_or_default();
    match crate::swarm::stop_swarm(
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

async fn delete_swarm(
    State(rt): State<Arc<AgentRuntime>>,
    Path(swarm_id): Path<String>,
) -> impl IntoResponse {
    match crate::swarm::delete_swarm(&rt, &swarm_id).await {
        Ok(Some(_)) => (
            StatusCode::OK,
            Json(json!({ "deleted": true, "id": swarm_id })),
        )
            .into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "deleted": false, "id": swarm_id, "error": format!("swarm `{swarm_id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn add_swarm_worker(
    State(rt): State<Arc<AgentRuntime>>,
    Path(swarm_id): Path<String>,
    Json(req): Json<AddSwarmWorkerRequest>,
) -> impl IntoResponse {
    match crate::swarm::add_worker(&rt, &swarm_id, req).await {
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

async fn stop_swarm_worker(
    State(rt): State<Arc<AgentRuntime>>,
    Path((swarm_id, worker_id)): Path<(String, String)>,
) -> impl IntoResponse {
    match crate::swarm::stop_worker(&rt, &swarm_id, &worker_id).await {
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

async fn retry_swarm_worker(
    State(rt): State<Arc<AgentRuntime>>,
    Path((swarm_id, worker_id)): Path<(String, String)>,
    req: Option<Json<RetrySwarmWorkerRequest>>,
) -> impl IntoResponse {
    let payload = req.map(|Json(r)| r).unwrap_or_default();
    match crate::swarm::retry_worker(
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

async fn get_swarm_worker_diff(
    State(rt): State<Arc<AgentRuntime>>,
    Path((swarm_id, worker_id)): Path<(String, String)>,
) -> impl IntoResponse {
    match crate::swarm::get_worker_worktree_diff(&rt, &swarm_id, &worker_id) {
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

async fn merge_swarm_worker_worktree(
    State(rt): State<Arc<AgentRuntime>>,
    Path((swarm_id, worker_id)): Path<(String, String)>,
    req: Option<Json<MergeSwarmWorktreeRequest>>,
) -> impl IntoResponse {
    let payload = req.map(|Json(r)| r).unwrap_or_default();
    match crate::swarm::merge_worker_worktree(&rt, &swarm_id, &worker_id, payload).await {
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

async fn update_swarm_worker_model(
    State(rt): State<Arc<AgentRuntime>>,
    Path((swarm_id, worker_id)): Path<(String, String)>,
    Json(req): Json<UpdateSwarmWorkerModelRequest>,
) -> impl IntoResponse {
    match crate::swarm::set_worker_model(
        &rt,
        &swarm_id,
        &worker_id,
        &req.model,
        req.reason.as_deref(),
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

async fn post_swarm_message(
    State(rt): State<Arc<AgentRuntime>>,
    Path(swarm_id): Path<String>,
    Json(req): Json<PostSwarmMessageRequest>,
) -> impl IntoResponse {
    let sender = req.sender.as_deref().unwrap_or("user");
    let kind = req.kind.as_deref().unwrap_or("user_steer");
    match crate::swarm::post_board_message(&rt, &swarm_id, sender, &req.content, kind).await {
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

async fn list_subagents(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<SubagentsQuery>,
) -> impl IntoResponse {
    match rt.db.list_subagent_runs(q.thread_id.as_deref(), q.limit) {
        Ok(list) => (StatusCode::OK, Json(json!(list))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn get_subagent(
    State(rt): State<Arc<AgentRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match rt.db.get_subagent_run(&id) {
        Ok(Some(record)) => (StatusCode::OK, Json(json!(record))).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("subagent `{id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

fn agent_raw_payload(rt: &AgentRuntime, def: &AgentDefinition, raw: String) -> serde_json::Value {
    let provider = def
        .meta
        .provider
        .clone()
        .unwrap_or_else(|| rt.providers.default_name());
    json!({
        "id": def.meta.id,
        "raw": raw,
        "meta": {
            "id": def.meta.id,
            "name": def.meta.name,
            "version": def.meta.version,
            "description": def.meta.description,
            "enabled": def.meta.enabled,
            "provider": provider,
            "triggers": def.meta.triggers,
            "tools": def.meta.tools,
            "mcp_servers": def.meta.mcp_servers,
            "max_steps": def.meta.max_steps,
        },
        "runbook": def.instructions,
    })
}

// ---------------------------------------------------------------------------
// Workspace Context APIs (Files Explorer, Git Changes/Diff, Session Terminal)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct WorkspaceTreeQuery {
    #[serde(default)]
    root: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    show_hidden: bool,
}

#[derive(Debug, Deserialize)]
struct WorkspaceFileQuery {
    #[serde(default)]
    root: Option<String>,
    path: String,
}

#[derive(Debug, Serialize)]
struct WorkspaceChangedFile {
    path: String,
    status: String,
}

#[derive(Debug, Serialize)]
struct WorkspaceEntry {
    name: String,
    rel_path: String,
    is_dir: bool,
    size: u64,
    git_status: Option<String>,
}

fn resolve_workspace_root(rt: &AgentRuntime, requested: Option<&str>) -> Result<PathBuf, String> {
    let fallback_dir = rt.current_default_working_directory();
    let raw = requested
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&fallback_dir);
    let path = PathBuf::from(raw);
    let canon = fs::canonicalize(&path)
        .map_err(|err| format!("workspace directory `{raw}` is not accessible: {err}"))?;
    if !canon.is_dir() {
        return Err(format!("workspace path `{raw}` is not a directory"));
    }
    Ok(canon)
}

fn resolve_contained_path(root: &PathBuf, rel: &str) -> Result<PathBuf, String> {
    let trimmed = rel.trim().trim_start_matches(['/', '\\']);
    if trimmed.is_empty() {
        return Ok(root.clone());
    }
    let joined = root.join(trimmed);
    let canon = fs::canonicalize(&joined)
        .map_err(|err| format!("path `{trimmed}` not found: {err}"))?;
    if !canon.starts_with(root) {
        return Err("path escapes workspace root".to_string());
    }
    Ok(canon)
}

fn strip_windows_verbatim(p: &std::path::Path) -> String {
    let s = p.to_string_lossy().to_string();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}

fn normalize_rel_slashes(p: &std::path::Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

async fn read_git_info(root: &PathBuf) -> (bool, Option<String>, Vec<WorkspaceChangedFile>) {
    let branch_out = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        tokio::process::Command::new("git")
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .current_dir(root)
            .output(),
    )
    .await;

    let (is_git_repo, branch) = match branch_out {
        Ok(Ok(out)) if out.status.success() => {
            let b = String::from_utf8_lossy(&out.stdout).trim().to_string();
            (true, if b.is_empty() { None } else { Some(b) })
        }
        _ => return (false, None, Vec::new()),
    };

    let status_out = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        tokio::process::Command::new("git")
            .args(["status", "--porcelain", "-uall"])
            .current_dir(root)
            .output(),
    )
    .await;

    let mut changed = Vec::new();
    if let Ok(Ok(out)) = status_out {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                if line.len() < 4 {
                    continue;
                }
                let code = line[..2].trim();
                let mut file_part = line[3..].trim();
                if let Some((_, rhs)) = file_part.split_once(" -> ") {
                    file_part = rhs.trim();
                }
                let clean_path = file_part.trim_matches('"').replace('\\', "/");
                if clean_path.is_empty() {
                    continue;
                }
                let status = if code == "??" {
                    "U".to_string()
                } else if code.contains('D') {
                    "D".to_string()
                } else if code.contains('A') {
                    "A".to_string()
                } else if code.contains('R') {
                    "R".to_string()
                } else {
                    "M".to_string()
                };
                changed.push(WorkspaceChangedFile {
                    path: clean_path,
                    status,
                });
                if changed.len() >= 300 {
                    break;
                }
            }
        }
    }

    (is_git_repo, branch, changed)
}

const SKIPPED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".next",
    "__pycache__",
    ".vite",
];

async fn workspace_tree(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<WorkspaceTreeQuery>,
) -> impl IntoResponse {
    let root = match resolve_workspace_root(&rt, q.root.as_deref()) {
        Ok(r) => r,
        Err(err) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))).into_response();
        }
    };

    let rel = q.path.as_deref().unwrap_or("").trim();
    let target_dir = match resolve_contained_path(&root, rel) {
        Ok(d) if d.is_dir() => d,
        Ok(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "target path is not a directory" })),
            )
                .into_response();
        }
        Err(err) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))).into_response();
        }
    };

    let (is_git_repo, git_branch, changed_files) = read_git_info(&root).await;
    let mut status_by_path: HashMap<String, String> = HashMap::new();
    for cf in &changed_files {
        status_by_path.insert(cf.path.clone(), cf.status.clone());
    }

    let read_dir = match fs::read_dir(&target_dir) {
        Ok(rd) => rd,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("failed to read directory: {err}") })),
            )
                .into_response();
        }
    };

    let mut entries = Vec::new();
    for item in read_dir.flatten() {
        let name = item.file_name().to_string_lossy().to_string();
        let meta = match item.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let is_dir = meta.is_dir();
        if !q.show_hidden && is_dir && SKIPPED_DIRS.contains(&name.as_str()) {
            continue;
        }
        let full = item.path();
        let rel_path = full
            .strip_prefix(&root)
            .map(normalize_rel_slashes)
            .unwrap_or_else(|_| name.clone());

        let git_status = if is_dir {
            let prefix = format!("{rel_path}/");
            changed_files
                .iter()
                .find(|c| c.path.starts_with(&prefix))
                .map(|_| "M".to_string())
        } else {
            status_by_path.get(&rel_path).cloned()
        };

        entries.push(WorkspaceEntry {
            name,
            rel_path,
            is_dir,
            size: if is_dir { 0 } else { meta.len() },
            git_status,
        });
    }

    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    let current_rel = target_dir
        .strip_prefix(&root)
        .map(normalize_rel_slashes)
        .unwrap_or_default();

    (
        StatusCode::OK,
        Json(json!({
            "root": strip_windows_verbatim(&root),
            "path": current_rel,
            "is_git_repo": is_git_repo,
            "git_branch": git_branch,
            "changed_files": changed_files,
            "entries": entries,
        })),
    )
        .into_response()
}

async fn workspace_file(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<WorkspaceFileQuery>,
) -> impl IntoResponse {
    let root = match resolve_workspace_root(&rt, q.root.as_deref()) {
        Ok(r) => r,
        Err(err) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))).into_response();
        }
    };
    let target = match resolve_contained_path(&root, &q.path) {
        Ok(p) if p.is_file() => p,
        Ok(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "target path is not a file" })),
            )
                .into_response();
        }
        Err(err) => {
            return (StatusCode::NOT_FOUND, Json(json!({ "error": err }))).into_response();
        }
    };

    const MAX_PREVIEW_BYTES: usize = 256 * 1024;
    let bytes = match fs::read(&target) {
        Ok(b) => b,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("failed to read file: {err}") })),
            )
                .into_response();
        }
    };

    let size = bytes.len();
    let truncated = size > MAX_PREVIEW_BYTES;
    let slice = if truncated {
        &bytes[..MAX_PREVIEW_BYTES]
    } else {
        &bytes[..]
    };
    let is_binary = slice.iter().take(4096).any(|&b| b == 0);
    let content = if is_binary {
        String::new()
    } else {
        String::from_utf8_lossy(slice).to_string()
    };
    let line_count = if is_binary {
        0
    } else {
        content.lines().count()
    };
    let rel_path = target
        .strip_prefix(&root)
        .map(normalize_rel_slashes)
        .unwrap_or_else(|_| q.path.clone());
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| rel_path.clone());

    (
        StatusCode::OK,
        Json(json!({
            "path": rel_path,
            "name": name,
            "size": size,
            "truncated": truncated,
            "is_binary": is_binary,
            "line_count": line_count,
            "content": content,
        })),
    )
        .into_response()
}

async fn workspace_diff(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<WorkspaceFileQuery>,
) -> impl IntoResponse {
    let root = match resolve_workspace_root(&rt, q.root.as_deref()) {
        Ok(r) => r,
        Err(err) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))).into_response();
        }
    };
    let rel = q.path.trim().trim_start_matches(['/', '\\']).replace('\\', "/");
    if rel.is_empty() || rel.contains("..") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid relative file path" })),
        )
            .into_response();
    }

    // Try unstaged diff first, then staged diff, then synthesize added diff for untracked files
    let unstaged = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio::process::Command::new("git")
            .args(["diff", "--no-color", "--", &rel])
            .current_dir(&root)
            .output(),
    )
    .await;

    let mut diff_text = match unstaged {
        Ok(Ok(out)) if out.status.success() => String::from_utf8_lossy(&out.stdout).to_string(),
        _ => String::new(),
    };

    if diff_text.trim().is_empty() {
        if let Ok(Ok(out)) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio::process::Command::new("git")
                .args(["diff", "--cached", "--no-color", "--", &rel])
                .current_dir(&root)
                .output(),
        )
        .await
        {
            if out.status.success() {
                diff_text = String::from_utf8_lossy(&out.stdout).to_string();
            }
        }
    }

    if diff_text.trim().is_empty() {
        if let Ok(target) = resolve_contained_path(&root, &rel) {
            if target.is_file() {
                if let Ok(bytes) = fs::read(&target) {
                    let slice = &bytes[..bytes.len().min(128 * 1024)];
                    if !slice.iter().take(4096).any(|&b| b == 0) {
                        let text = String::from_utf8_lossy(slice);
                        let lines: Vec<String> = text.lines().map(|l| format!("+{l}")).collect();
                        diff_text = format!(
                            "--- /dev/null\n+++ b/{rel}\n@@ -0,0 +1,{} @@\n{}",
                            lines.len(),
                            lines.join("\n")
                        );
                    }
                }
            }
        }
    }

    (
        StatusCode::OK,
        Json(json!({
            "path": rel,
            "diff": diff_text,
        })),
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// Shared CDP Browser REST + Live Screencast & Human Input WebSocket Bridge
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct BrowserNewTabRequest {
    #[serde(default)]
    url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum BrowserClientMsg {
    Navigate {
        url: String,
    },
    Reload,
    Back,
    Forward,
    Screenshot,
    Snapshot,
    Resize {
        width: u32,
        height: u32,
        #[serde(default)]
        mobile: bool,
        #[serde(default = "default_device_scale")]
        device_scale_factor: f64,
    },
    ResetViewport,
    InspectPoint {
        x: f64,
        y: f64,
        #[serde(default = "default_inspect_mode")]
        mode: String, // "hover" | "pick"
    },
    Mouse {
        action: String, // "mousePressed" | "mouseReleased" | "mouseMoved"
        x: f64,
        y: f64,
        #[serde(default = "default_mouse_button")]
        button: String,
        #[serde(default = "default_click_count")]
        click_count: u32,
        #[serde(default)]
        modifiers: u32,
    },
    Wheel {
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
    },
    Key {
        action: String, // "keyDown" | "keyUp" | "rawKeyDown"
        key: String,
        #[serde(default)]
        code: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        key_code: u32,
        #[serde(default)]
        modifiers: u32,
    },
    Text {
        text: String,
    },
}

fn default_mouse_button() -> String {
    "left".to_string()
}

fn default_click_count() -> u32 {
    1
}

fn default_device_scale() -> f64 {
    1.0
}

fn default_inspect_mode() -> String {
    "hover".to_string()
}

async fn browser_status(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    Json(rt.browser.status().await)
}

async fn browser_start(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match rt.browser.ensure_running().await {
        Ok(status) => (StatusCode::OK, Json(json!(status))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn browser_stop(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    let _ = rt.browser.stop().await;
    Json(rt.browser.status().await)
}

async fn browser_tabs(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    Json(rt.browser.list_tabs().await)
}

async fn browser_new_tab(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<BrowserNewTabRequest>,
) -> impl IntoResponse {
    if let Err(err) = rt.browser.ensure_running().await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response();
    }
    match rt.browser.new_tab(req.url.as_deref()).await {
        Ok(tab) => (StatusCode::CREATED, Json(json!(tab))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn browser_activate_tab(
    State(rt): State<Arc<AgentRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let _ = rt.browser.activate_tab(&id).await;
    Json(rt.browser.status().await)
}

async fn browser_close_tab(
    State(rt): State<Arc<AgentRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let _ = rt.browser.close_tab(&id).await;
    Json(rt.browser.status().await)
}

async fn ws_browser_handler(
    ws: WebSocketUpgrade,
    State(rt): State<Arc<AgentRuntime>>,
    Path(target_id): Path<String>,
) -> impl IntoResponse {
    let ws_url = match rt.browser.get_tab_ws_url(&target_id).await {
        Ok(u) => u,
        Err(err) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };
    let (vw, vh) = rt.browser.viewport_size();
    ws.on_upgrade(move |socket| handle_browser_cdp_socket(socket, ws_url, vw, vh))
}

fn format_cdp_remote_arg(arg: &serde_json::Value) -> String {
    if let Some(v) = arg.get("value") {
        if let Some(s) = v.as_str() {
            return s.to_string();
        }
        if !v.is_null() {
            return v.to_string();
        }
    }
    if let Some(desc) = arg.get("description").and_then(|d| d.as_str()) {
        return desc.to_string();
    }
    arg.get("type")
        .and_then(|t| t.as_str())
        .unwrap_or("undefined")
        .to_string()
}

fn truncate_browser_str(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn build_inspect_point_js(x: f64, y: f64) -> String {
    format!(
        r#"(() => {{
  const el = document.elementFromPoint({x}, {y});
  if (!el) return null;
  const r = el.getBoundingClientRect();
  const cs = window.getComputedStyle(el);
  const tag = (el.tagName || '').toLowerCase();
  const id = el.id ? String(el.id) : '';
  const cls = typeof el.className === 'string'
    ? el.className.trim().split(/\s+/).filter(Boolean).slice(0, 6)
    : [];
  const makeSelector = (node) => {{
    if (!node || node.nodeType !== 1) return '';
    if (node.id) return '#' + CSS.escape(node.id);
    const parts = [];
    let cur = node;
    let depth = 0;
    while (cur && cur.nodeType === 1 && depth < 4) {{
      let part = cur.tagName.toLowerCase();
      if (cur.id) {{
        parts.unshift('#' + CSS.escape(cur.id));
        break;
      }}
      const cList = typeof cur.className === 'string'
        ? cur.className.trim().split(/\s+/).filter(Boolean).slice(0, 2)
        : [];
      if (cList.length) part += '.' + cList.map((c) => CSS.escape(c)).join('.');
      const parent = cur.parentElement;
      if (parent) {{
        const same = Array.from(parent.children).filter((ch) => ch.tagName === cur.tagName);
        if (same.length > 1) part += ':nth-of-type(' + (same.indexOf(cur) + 1) + ')';
      }}
      parts.unshift(part);
      cur = parent;
      depth++;
    }}
    return parts.join(' > ');
  }};
  const rawText = (el.innerText || el.textContent || '').replace(/\s+/g, ' ').trim();
  const outer = (el.outerHTML || '').replace(/\s+/g, ' ').trim();
  return {{
    tag,
    id,
    classes: cls,
    selector: makeSelector(el),
    role: el.getAttribute('role') || '',
    name: el.getAttribute('aria-label') || el.getAttribute('placeholder') || el.getAttribute('alt') || el.getAttribute('title') || '',
    href: el.getAttribute('href') || '',
    text: rawText.slice(0, 180),
    outerHtml: outer.slice(0, 320),
    rect: {{
      x: Math.round(r.left),
      y: Math.round(r.top),
      width: Math.round(r.width),
      height: Math.round(r.height),
    }},
    styles: {{
      color: cs.color || '',
      background: cs.backgroundColor || '',
      fontSize: cs.fontSize || '',
      display: cs.display || '',
      padding: cs.padding || '',
    }},
  }};
}})()"#
    )
}

async fn handle_browser_cdp_socket(
    client_socket: WebSocket,
    cdp_ws_url: String,
    vw: u32,
    vh: u32,
) {
    use tokio_tungstenite::tungstenite::Message as TgMsg;

    let Ok((cdp_ws, _)) = tokio_tungstenite::connect_async(&cdp_ws_url).await else {
        let mut s = client_socket;
        let _ = s
            .send(Message::Text(
                json!({ "type": "error", "message": "Failed to attach to Chromium CDP target" })
                    .to_string(),
            ))
            .await;
        return;
    };

    let (mut cdp_sink, mut cdp_stream) = cdp_ws.split();
    let (mut ui_sink, mut ui_stream) = client_socket.split();

    let (cdp_tx, mut cdp_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let (ui_tx, mut ui_rx) = tokio::sync::mpsc::unbounded_channel::<String>();

    let next_id = Arc::new(std::sync::atomic::AtomicU64::new(1));
    let cur_vw = Arc::new(std::sync::atomic::AtomicU32::new(vw));
    let cur_vh = Arc::new(std::sync::atomic::AtomicU32::new(vh));

    let send_cdp = |tx: &tokio::sync::mpsc::UnboundedSender<String>,
                    id_gen: &Arc<std::sync::atomic::AtomicU64>,
                    method: &str,
                    params: serde_json::Value|
     -> u64 {
        let id = id_gen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let msg = json!({ "id": id, "method": method, "params": params }).to_string();
        let _ = tx.send(msg);
        id
    };

    // Enable Page, Runtime (console/exceptions), Log, and Network domains
    send_cdp(&cdp_tx, &next_id, "Page.enable", json!({}));
    send_cdp(&cdp_tx, &next_id, "Runtime.enable", json!({}));
    send_cdp(&cdp_tx, &next_id, "Log.enable", json!({}));
    send_cdp(&cdp_tx, &next_id, "Network.enable", json!({}));
    send_cdp(
        &cdp_tx,
        &next_id,
        "Page.startScreencast",
        json!({
            "format": "jpeg",
            "quality": 90,
            "maxWidth": vw,
            "maxHeight": vh,
            "everyNthFrame": 1
        }),
    );
    let initial_shot_id = send_cdp(
        &cdp_tx,
        &next_id,
        "Page.captureScreenshot",
        json!({ "format": "jpeg", "quality": 90 }),
    );
    let history_req_ids = Arc::new(std::sync::Mutex::new(HashMap::<u64, &'static str>::new()));
    let inspect_req_ids = Arc::new(std::sync::Mutex::new(HashMap::<u64, String>::new()));
    let snapshot_req_ids = Arc::new(std::sync::Mutex::new(std::collections::HashSet::<u64>::new()));

    let cdp_writer = tokio::spawn(async move {
        while let Some(msg) = cdp_rx.recv().await {
            if cdp_sink.send(TgMsg::Text(msg)).await.is_err() {
                break;
            }
        }
    });

    let ui_writer = tokio::spawn(async move {
        while let Some(msg) = ui_rx.recv().await {
            if ui_sink.send(Message::Text(msg)).await.is_err() {
                break;
            }
        }
    });

    // Forward CDP events (screencast frames, navigation, console, network, inspect, snapshots) to UI
    let cdp_tx_ack = cdp_tx.clone();
    let ui_tx_ev = ui_tx.clone();
    let id_gen_ack = Arc::clone(&next_id);
    let hist_map_reader = Arc::clone(&history_req_ids);
    let inspect_map_reader = Arc::clone(&inspect_req_ids);
    let snapshot_set_reader = Arc::clone(&snapshot_req_ids);
    let cur_vw_reader = Arc::clone(&cur_vw);
    let cur_vh_reader = Arc::clone(&cur_vh);

    let cdp_reader = tokio::spawn(async move {
        while let Some(Ok(frame)) = cdp_stream.next().await {
            let TgMsg::Text(text) = frame else { continue };
            let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };

            if let Some(method) = val.get("method").and_then(|m| m.as_str()) {
                match method {
                    "Page.screencastFrame" => {
                        let params = val.get("params");
                        if let Some(sid) = params
                            .and_then(|p| p.get("sessionId"))
                            .and_then(|s| s.as_u64())
                        {
                            let ack_id =
                                id_gen_ack.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let _ = cdp_tx_ack.send(
                                json!({
                                    "id": ack_id,
                                    "method": "Page.screencastFrameAck",
                                    "params": { "sessionId": sid }
                                })
                                .to_string(),
                            );
                        }
                        if let Some(data) = params
                            .and_then(|p| p.get("data"))
                            .and_then(|d| d.as_str())
                        {
                            let meta = params.and_then(|p| p.get("metadata"));
                            let active_w = cur_vw_reader.load(std::sync::atomic::Ordering::Relaxed);
                            let active_h = cur_vh_reader.load(std::sync::atomic::Ordering::Relaxed);
                            let width = meta
                                .and_then(|m| m.get("deviceWidth"))
                                .and_then(|v| v.as_f64())
                                .unwrap_or(active_w as f64);
                            let height = meta
                                .and_then(|m| m.get("deviceHeight"))
                                .and_then(|v| v.as_f64())
                                .unwrap_or(active_h as f64);
                            let _ = ui_tx_ev.send(
                                json!({
                                    "type": "frame",
                                    "data": data,
                                    "width": width,
                                    "height": height,
                                })
                                .to_string(),
                            );
                        }
                    }
                    "Page.frameNavigated" => {
                        let frame_obj = val.get("params").and_then(|p| p.get("frame"));
                        let is_top = frame_obj.and_then(|f| f.get("parentId")).is_none();
                        if is_top {
                            if let Some(url) = frame_obj
                                .and_then(|f| f.get("url"))
                                .and_then(|u| u.as_str())
                            {
                                let _ = ui_tx_ev.send(
                                    json!({ "type": "navigated", "url": url }).to_string(),
                                );
                            }
                        }
                    }
                    "Page.navigatedWithinDocument" => {
                        if let Some(url) = val
                            .get("params")
                            .and_then(|p| p.get("url"))
                            .and_then(|u| u.as_str())
                        {
                            let _ = ui_tx_ev
                                .send(json!({ "type": "navigated", "url": url }).to_string());
                        }
                    }
                    "Runtime.consoleAPICalled" => {
                        if let Some(params) = val.get("params") {
                            let raw_type = params
                                .get("type")
                                .and_then(|t| t.as_str())
                                .unwrap_or("log");
                            let level = match raw_type {
                                "warning" => "warn",
                                "error" | "assert" => "error",
                                "info" => "info",
                                "debug" | "trace" => "debug",
                                _ => "log",
                            };
                            let text_parts: Vec<String> = params
                                .get("args")
                                .and_then(|a| a.as_array())
                                .map(|arr| arr.iter().map(format_cdp_remote_arg).collect())
                                .unwrap_or_default();
                            let msg_text = truncate_browser_str(&text_parts.join(" "), 600);
                            let url = params
                                .get("stackTrace")
                                .and_then(|st| st.get("callFrames"))
                                .and_then(|cf| cf.as_array())
                                .and_then(|arr| arr.first())
                                .and_then(|f| f.get("url"))
                                .and_then(|u| u.as_str())
                                .unwrap_or("");
                            let line = params
                                .get("stackTrace")
                                .and_then(|st| st.get("callFrames"))
                                .and_then(|cf| cf.as_array())
                                .and_then(|arr| arr.first())
                                .and_then(|f| f.get("lineNumber"))
                                .and_then(|n| n.as_u64());
                            let _ = ui_tx_ev.send(
                                json!({
                                    "type": "console",
                                    "level": level,
                                    "text": msg_text,
                                    "url": url,
                                    "line": line,
                                    "source": "console",
                                    "timestamp": chrono::Utc::now().timestamp_millis(),
                                })
                                .to_string(),
                            );
                        }
                    }
                    "Runtime.exceptionThrown" => {
                        if let Some(details) = val
                            .get("params")
                            .and_then(|p| p.get("exceptionDetails"))
                        {
                            let desc = details
                                .get("exception")
                                .and_then(|e| e.get("description"))
                                .and_then(|d| d.as_str())
                                .or_else(|| details.get("text").and_then(|t| t.as_str()))
                                .unwrap_or("Uncaught exception");
                            let url = details.get("url").and_then(|u| u.as_str()).unwrap_or("");
                            let line = details.get("lineNumber").and_then(|n| n.as_u64());
                            let _ = ui_tx_ev.send(
                                json!({
                                    "type": "console",
                                    "level": "error",
                                    "text": truncate_browser_str(desc, 600),
                                    "url": url,
                                    "line": line,
                                    "source": "exception",
                                    "timestamp": chrono::Utc::now().timestamp_millis(),
                                })
                                .to_string(),
                            );
                        }
                    }
                    "Log.entryAdded" => {
                        if let Some(entry) = val.get("params").and_then(|p| p.get("entry")) {
                            let raw_level = entry
                                .get("level")
                                .and_then(|l| l.as_str())
                                .unwrap_or("info");
                            let level = match raw_level {
                                "warning" => "warn",
                                "error" => "error",
                                "verbose" => "debug",
                                _ => "info",
                            };
                            let text = entry.get("text").and_then(|t| t.as_str()).unwrap_or("");
                            let url = entry.get("url").and_then(|u| u.as_str()).unwrap_or("");
                            let source = entry
                                .get("source")
                                .and_then(|s| s.as_str())
                                .unwrap_or("browser");
                            let _ = ui_tx_ev.send(
                                json!({
                                    "type": "console",
                                    "level": level,
                                    "text": truncate_browser_str(text, 600),
                                    "url": url,
                                    "source": source,
                                    "timestamp": chrono::Utc::now().timestamp_millis(),
                                })
                                .to_string(),
                            );
                        }
                    }
                    "Network.requestWillBeSent" => {
                        if let Some(params) = val.get("params") {
                            let req_id = params
                                .get("requestId")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let req = params.get("request");
                            let method = req
                                .and_then(|r| r.get("method"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("GET");
                            let url = req
                                .and_then(|r| r.get("url"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            if !req_id.is_empty() && !url.starts_with("data:") {
                                let res_type = params
                                    .get("type")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("Other");
                                let _ = ui_tx_ev.send(
                                    json!({
                                        "type": "network",
                                        "phase": "start",
                                        "request_id": req_id,
                                        "method": method,
                                        "url": truncate_browser_str(url, 300),
                                        "resource_type": res_type,
                                        "timestamp": chrono::Utc::now().timestamp_millis(),
                                    })
                                    .to_string(),
                                );
                            }
                        }
                    }
                    "Network.responseReceived" => {
                        if let Some(params) = val.get("params") {
                            let req_id = params
                                .get("requestId")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let resp = params.get("response");
                            let status = resp
                                .and_then(|r| r.get("status"))
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0);
                            let status_text = resp
                                .and_then(|r| r.get("statusText"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let mime = resp
                                .and_then(|r| r.get("mimeType"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let url = resp
                                .and_then(|r| r.get("url"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let res_type = params
                                .get("type")
                                .and_then(|v| v.as_str())
                                .unwrap_or("Other");
                            if !req_id.is_empty() && !url.starts_with("data:") {
                                let _ = ui_tx_ev.send(
                                    json!({
                                        "type": "network",
                                        "phase": "response",
                                        "request_id": req_id,
                                        "status": status,
                                        "status_text": status_text,
                                        "mime_type": mime,
                                        "url": truncate_browser_str(url, 300),
                                        "resource_type": res_type,
                                        "timestamp": chrono::Utc::now().timestamp_millis(),
                                    })
                                    .to_string(),
                                );
                            }
                        }
                    }
                    "Network.loadingFailed" => {
                        if let Some(params) = val.get("params") {
                            let req_id = params
                                .get("requestId")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let err_text = params
                                .get("errorText")
                                .and_then(|v| v.as_str())
                                .unwrap_or("Failed");
                            let canceled = params
                                .get("canceled")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            if !req_id.is_empty() {
                                let _ = ui_tx_ev.send(
                                    json!({
                                        "type": "network",
                                        "phase": "failed",
                                        "request_id": req_id,
                                        "error_text": err_text,
                                        "canceled": canceled,
                                        "timestamp": chrono::Utc::now().timestamp_millis(),
                                    })
                                    .to_string(),
                                );
                            }
                        }
                    }
                    _ => {}
                }
            } else if let Some(resp_id) = val.get("id").and_then(|i| i.as_u64()) {
                // Handle element inspection responses
                let inspect_mode = inspect_map_reader
                    .lock()
                    .ok()
                    .and_then(|mut m| m.remove(&resp_id));
                if let Some(mode) = inspect_mode {
                    let elem = val
                        .get("result")
                        .and_then(|r| r.get("result"))
                        .and_then(|r| r.get("value"))
                        .cloned()
                        .unwrap_or(serde_json::Value::Null);
                    let _ = ui_tx_ev.send(
                        json!({
                            "type": "inspect_result",
                            "mode": mode,
                            "element": elem,
                        })
                        .to_string(),
                    );
                    continue;
                }

                // Handle high-res PNG snapshot vs normal JPEG screencast frame
                let is_snapshot = snapshot_set_reader
                    .lock()
                    .ok()
                    .map(|mut s| s.remove(&resp_id))
                    .unwrap_or(false);

                if let Some(data) = val
                    .get("result")
                    .and_then(|r| r.get("data"))
                    .and_then(|d| d.as_str())
                {
                    let active_w = cur_vw_reader.load(std::sync::atomic::Ordering::Relaxed);
                    let active_h = cur_vh_reader.load(std::sync::atomic::Ordering::Relaxed);
                    if is_snapshot {
                        let _ = ui_tx_ev.send(
                            json!({
                                "type": "snapshot",
                                "data": data,
                                "width": active_w,
                                "height": active_h,
                            })
                            .to_string(),
                        );
                    } else if resp_id == initial_shot_id || !data.is_empty() {
                        let _ = ui_tx_ev.send(
                            json!({
                                "type": "frame",
                                "data": data,
                                "width": active_w,
                                "height": active_h,
                            })
                            .to_string(),
                        );
                    }
                }

                // Handle Back / Forward history lookup response
                let dir_opt = hist_map_reader
                    .lock()
                    .ok()
                    .and_then(|mut m| m.remove(&resp_id));
                if let Some(dir) = dir_opt {
                    if let Some(res) = val.get("result") {
                        let cur_idx = res
                            .get("currentIndex")
                            .and_then(|v| v.as_i64())
                            .unwrap_or(0);
                        if let Some(entries) = res.get("entries").and_then(|v| v.as_array()) {
                            let target_idx = if dir == "back" {
                                cur_idx - 1
                            } else {
                                cur_idx + 1
                            };
                            if target_idx >= 0 && (target_idx as usize) < entries.len() {
                                if let Some(entry_id) = entries[target_idx as usize]
                                    .get("id")
                                    .and_then(|v| v.as_i64())
                                {
                                    let nav_id = id_gen_ack
                                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    let _ = cdp_tx_ack.send(
                                        json!({
                                            "id": nav_id,
                                            "method": "Page.navigateToHistoryEntry",
                                            "params": { "entryId": entry_id }
                                        })
                                        .to_string(),
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    });

    // Forward human input, viewport resize, element inspection & navigation commands into CDP
    while let Some(Ok(msg)) = ui_stream.next().await {
        match msg {
            Message::Text(text) => {
                let Ok(cmd) = serde_json::from_str::<BrowserClientMsg>(&text) else {
                    continue;
                };
                match cmd {
                    BrowserClientMsg::Navigate { url } => {
                        send_cdp(&cdp_tx, &next_id, "Page.navigate", json!({ "url": url }));
                    }
                    BrowserClientMsg::Reload => {
                        send_cdp(&cdp_tx, &next_id, "Page.reload", json!({}));
                    }
                    BrowserClientMsg::Back => {
                        let req_id = send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Page.getNavigationHistory",
                            json!({}),
                        );
                        if let Ok(mut m) = history_req_ids.lock() {
                            m.insert(req_id, "back");
                        }
                    }
                    BrowserClientMsg::Forward => {
                        let req_id = send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Page.getNavigationHistory",
                            json!({}),
                        );
                        if let Ok(mut m) = history_req_ids.lock() {
                            m.insert(req_id, "forward");
                        }
                    }
                    BrowserClientMsg::Screenshot => {
                        send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Page.captureScreenshot",
                            json!({ "format": "jpeg", "quality": 90 }),
                        );
                    }
                    BrowserClientMsg::Snapshot => {
                        let req_id = send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Page.captureScreenshot",
                            json!({ "format": "png" }),
                        );
                        if let Ok(mut s) = snapshot_req_ids.lock() {
                            s.insert(req_id);
                        }
                    }
                    BrowserClientMsg::Resize {
                        width,
                        height,
                        mobile,
                        device_scale_factor,
                    } => {
                        let w = width.clamp(280, 2560);
                        let h = height.clamp(280, 2000);
                        let dpr = if device_scale_factor.is_finite() && device_scale_factor > 0.0 {
                            device_scale_factor.clamp(1.0, 2.0)
                        } else {
                            1.0
                        };
                        let max_w = ((w as f64 * dpr).round() as u32).clamp(320, 2560);
                        let max_h = ((h as f64 * dpr).round() as u32).clamp(240, 1600);
                        cur_vw.store(w, std::sync::atomic::Ordering::Relaxed);
                        cur_vh.store(h, std::sync::atomic::Ordering::Relaxed);
                        send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Emulation.setDeviceMetricsOverride",
                            json!({
                                "width": w,
                                "height": h,
                                "deviceScaleFactor": dpr,
                                "mobile": mobile,
                            }),
                        );
                        send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Emulation.setTouchEmulationEnabled",
                            json!({
                                "enabled": mobile,
                                "maxTouchPoints": if mobile { 5 } else { 1 },
                            }),
                        );
                        send_cdp(&cdp_tx, &next_id, "Page.stopScreencast", json!({}));
                        send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Page.startScreencast",
                            json!({
                                "format": "jpeg",
                                "quality": 90,
                                "maxWidth": max_w,
                                "maxHeight": max_h,
                                "everyNthFrame": 1
                            }),
                        );
                        send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Page.captureScreenshot",
                            json!({ "format": "jpeg", "quality": 90 }),
                        );
                        let _ = ui_tx.send(
                            json!({
                                "type": "resized",
                                "width": w,
                                "height": h,
                                "mobile": mobile,
                            })
                            .to_string(),
                        );
                    }
                    BrowserClientMsg::ResetViewport => {
                        cur_vw.store(vw, std::sync::atomic::Ordering::Relaxed);
                        cur_vh.store(vh, std::sync::atomic::Ordering::Relaxed);
                        send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Emulation.clearDeviceMetricsOverride",
                            json!({}),
                        );
                        send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Emulation.setTouchEmulationEnabled",
                            json!({ "enabled": false }),
                        );
                        send_cdp(&cdp_tx, &next_id, "Page.stopScreencast", json!({}));
                        send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Page.startScreencast",
                            json!({
                                "format": "jpeg",
                                "quality": 90,
                                "maxWidth": vw,
                                "maxHeight": vh,
                                "everyNthFrame": 1
                            }),
                        );
                        send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Page.captureScreenshot",
                            json!({ "format": "jpeg", "quality": 90 }),
                        );
                        let _ = ui_tx.send(
                            json!({
                                "type": "resized",
                                "width": vw,
                                "height": vh,
                                "mobile": false,
                            })
                            .to_string(),
                        );
                    }
                    BrowserClientMsg::InspectPoint { x, y, mode } => {
                        let expr = build_inspect_point_js(x, y);
                        let req_id = send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Runtime.evaluate",
                            json!({
                                "expression": expr,
                                "returnByValue": true,
                                "silent": true,
                            }),
                        );
                        if let Ok(mut m) = inspect_req_ids.lock() {
                            m.insert(req_id, mode);
                        }
                    }
                    BrowserClientMsg::Mouse {
                        action,
                        x,
                        y,
                        button,
                        click_count,
                        modifiers,
                    } => {
                        send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Input.dispatchMouseEvent",
                            json!({
                                "type": action,
                                "x": x,
                                "y": y,
                                "button": button,
                                "clickCount": click_count,
                                "modifiers": modifiers
                            }),
                        );
                    }
                    BrowserClientMsg::Wheel {
                        x,
                        y,
                        delta_x,
                        delta_y,
                    } => {
                        send_cdp(
                            &cdp_tx,
                            &next_id,
                            "Input.dispatchMouseEvent",
                            json!({
                                "type": "mouseWheel",
                                "x": x,
                                "y": y,
                                "deltaX": delta_x,
                                "deltaY": delta_y
                            }),
                        );
                    }
                    BrowserClientMsg::Key {
                        action,
                        key,
                        code,
                        text,
                        key_code,
                        modifiers,
                    } => {
                        let mut params = json!({
                            "type": action,
                            "key": key,
                            "code": code,
                            "windowsVirtualKeyCode": key_code,
                            "nativeVirtualKeyCode": key_code,
                            "modifiers": modifiers
                        });
                        if let Some(t) = text {
                            params["text"] = json!(t);
                        }
                        send_cdp(&cdp_tx, &next_id, "Input.dispatchKeyEvent", params);
                    }
                    BrowserClientMsg::Text { text } => {
                        send_cdp(&cdp_tx, &next_id, "Input.insertText", json!({ "text": text }));
                    }
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    // Stop screencast cleanly when the UI tab disconnects (browser stays alive for agent!)
    send_cdp(&cdp_tx, &next_id, "Page.stopScreencast", json!({}));
    cdp_reader.abort();
    cdp_writer.abort();
    ui_writer.abort();
}

#[derive(Debug, Deserialize)]
struct ExternalThreadsQuery {
    #[serde(default = "default_external_threads_limit")]
    limit: usize,
}

fn default_external_threads_limit() -> usize {
    50
}

fn extract_bearer_or_header(headers: &HeaderMap, alt_header: &str) -> Option<String> {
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
    // Always allow health checks and CORS preflights; `/api/inbox/*` enforces its own secret check.
    if req.method() == axum::http::Method::OPTIONS
        || path == "/api/health"
        || path.starts_with("/api/inbox/")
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

async fn ingest_inbox_event(
    State(rt): State<Arc<AgentRuntime>>,
    Path(source): Path<String>,
    headers: HeaderMap,
    Json(req): Json<InboxEventRequest>,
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

    match rt.ingest_inbox_event(&source, req).await {
        Ok(resp) => (StatusCode::ACCEPTED, Json(resp)).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn list_external_threads(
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

async fn get_run_audit_bundle(
    State(rt): State<Arc<AgentRuntime>>,
    Path(run_id): Path<String>,
) -> impl IntoResponse {
    match rt.build_run_audit_bundle(&run_id) {
        Ok(Some(bundle)) => (StatusCode::OK, Json(bundle)).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("run `{run_id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Default, Deserialize)]
struct PickFolderRequest {
    #[serde(default)]
    initial_dir: Option<String>,
    #[serde(default)]
    title: Option<String>,
}

async fn workspace_pick_folder(
    State(rt): State<Arc<AgentRuntime>>,
    body: Option<Json<PickFolderRequest>>,
) -> impl IntoResponse {
    let req = body.map(|Json(v)| v).unwrap_or_default();
    let initial_dir = req
        .initial_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| Some(rt.current_default_working_directory()));
    let title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Select Working Directory")
        .to_string();

    let result = tokio::task::spawn_blocking(move || pick_folder_native(initial_dir, &title)).await;
    match result {
        Ok(Ok(Some(path))) => (
            StatusCode::OK,
            Json(json!({ "path": path, "canceled": false })),
        )
            .into_response(),
        Ok(Ok(None)) => (
            StatusCode::OK,
            Json(json!({ "path": serde_json::Value::Null, "canceled": true })),
        )
            .into_response(),
        Ok(Err(err)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("folder picker task failed: {err}") })),
        )
            .into_response(),
    }
}

#[cfg(target_os = "windows")]
fn pick_folder_native(initial_dir: Option<String>, title: &str) -> Result<Option<String>, String> {
    use std::process::Command;

    let safe_title = title.replace('\'', "''");
    let safe_init = initial_dir
        .as_deref()
        .filter(|p| std::path::Path::new(p).is_dir())
        .map(|p| p.replace('\'', "''"))
        .unwrap_or_default();

    // Use modern Windows Explorer file/folder picker dialog via System.Windows.Forms in STA mode
    let ps_script = format!(
        "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
         Add-Type -AssemblyName System.Windows.Forms; \
         [System.Windows.Forms.Application]::EnableVisualStyles(); \
         $owner = New-Object System.Windows.Forms.Form; \
         $owner.TopMost = $true; \
         $owner.StartPosition = 'CenterScreen'; \
         $owner.ShowInTaskbar = $false; \
         $owner.Opacity = 0; \
         $owner.Show(); \
         $owner.Activate(); \
         $dlg = New-Object System.Windows.Forms.OpenFileDialog; \
         $dlg.Title = '{safe_title}'; \
         $dlg.ValidateNames = $false; \
         $dlg.CheckFileExists = $false; \
         $dlg.CheckPathExists = $true; \
         $dlg.FileName = 'Select Folder'; \
         $init = '{safe_init}'; \
         if ($init -and (Test-Path -LiteralPath $init -PathType Container)) {{ $dlg.InitialDirectory = $init }}; \
         $res = $dlg.ShowDialog($owner); \
         $owner.Close(); \
         $owner.Dispose(); \
         if ($res -eq [System.Windows.Forms.DialogResult]::OK) {{ \
           $chosen = [System.IO.Path]::GetDirectoryName($dlg.FileName); \
           if ($chosen) {{ Write-Output $chosen }} \
         }}"
    );

    let output = Command::new("powershell")
        .args(["-NoProfile", "-STA", "-Command", &ps_script])
        .output()
        .map_err(|e| format!("failed to launch native folder picker: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "native folder picker exited with error".to_string()
        } else {
            stderr
        });
    }

    let picked = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if picked.is_empty() {
        Ok(None)
    } else {
        Ok(Some(picked))
    }
}

#[cfg(target_os = "macos")]
fn pick_folder_native(initial_dir: Option<String>, title: &str) -> Result<Option<String>, String> {
    use std::process::Command;
    let safe_title = title.replace('"', "\\\"");
    let script = match initial_dir.filter(|p| std::path::Path::new(p).is_dir()) {
        Some(dir) => format!(
            "POSIX path of (choose folder with prompt \"{}\" default location POSIX file \"{}\")",
            safe_title,
            dir.replace('"', "\\\"")
        ),
        None => format!("POSIX path of (choose folder with prompt \"{}\")", safe_title),
    };
    let output = Command::new("osascript")
        .args(["-e", &script])
        .output()
        .map_err(|e| format!("failed to launch folder picker: {e}"))?;
    if !output.status.success() {
        return Ok(None);
    }
    let picked = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok((!picked.is_empty()).then_some(picked))
}

#[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
fn pick_folder_native(initial_dir: Option<String>, title: &str) -> Result<Option<String>, String> {
    use std::process::Command;
    let mut cmd = Command::new("zenity");
    cmd.args(["--file-selection", "--directory", "--title", title]);
    if let Some(dir) = initial_dir.filter(|p| std::path::Path::new(p).is_dir()) {
        cmd.arg(format!("--filename={dir}/"));
    }
    let output = cmd
        .output()
        .map_err(|e| format!("failed to launch folder picker (zenity): {e}"))?;
    if !output.status.success() {
        return Ok(None);
    }
    let picked = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok((!picked.is_empty()).then_some(picked))
}

// ---------------------------------------------------------------------------
// Encrypted Secrets Vault API (Write-Only: NEVER returns plaintext values)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct UpsertSecretRequest {
    value: String,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ImportDotenvRequest {
    #[serde(default = "default_true_bool")]
    scrub_dotenv: bool,
}

fn collect_known_secret_slots(rt: &AgentRuntime) -> Vec<KnownSecretSlot> {
    let mut slots: Vec<KnownSecretSlot> = Vec::new();
    let mut push_slot = |name: &str, scope: &str, description: &str, reference: String| {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return;
        }
        slots.push(KnownSecretSlot {
            name: trimmed.to_string(),
            scope: scope.to_string(),
            description: description.to_string(),
            referenced_by: vec![reference],
        });
    };

    // Providers
    push_slot(
        &rt.cfg.providers.gemini.api_key_env,
        "provider",
        "Google Gemini API key",
        "providers.gemini".to_string(),
    );
    push_slot(
        &rt.cfg.providers.openai_compat.api_key_env,
        "provider",
        "OpenAI-compatible provider API key",
        "providers.openai_compat".to_string(),
    );

    let copilot_cfg = rt.copilot_config();
    push_slot(
        "GITHUB_TOKEN",
        "provider",
        "GitHub Copilot / GitHub personal access token",
        "providers.copilot".to_string(),
    );
    if let Some(ref byok) = copilot_cfg.byok {
        if !byok.api_key_env.trim().is_empty() {
            push_slot(
                &byok.api_key_env,
                "provider",
                default_description_for_key(&byok.api_key_env),
                "providers.copilot.byok".to_string(),
            );
        }
        if let Some(ref bearer) = byok.bearer_token_env {
            if !bearer.trim().is_empty() {
                push_slot(
                    bearer,
                    "provider",
                    "Copilot SDK BYOK bearer token",
                    "providers.copilot.byok".to_string(),
                );
            }
        }
    }
    for (id, custom) in &rt.cfg.providers.custom {
        if !custom.api_key_env.trim().is_empty() {
            push_slot(
                &custom.api_key_env,
                "provider",
                &format!("API key for custom provider `{id}`"),
                format!("providers.custom.{id}"),
            );
        }
    }

    // Voice STT (strictly isolated dedicated keys separated from Chat LLM provider keys)
    let voice_cfg = rt.voice_config();
    push_slot(
        &voice_cfg.azure_api_key_env,
        "voice",
        "Dedicated Azure OpenAI Voice STT API key",
        "voice.azure_openai".to_string(),
    );
    push_slot(
        &voice_cfg.gemini_api_key_env,
        "voice",
        "Dedicated Google Gemini Voice STT API key",
        "voice.gemini".to_string(),
    );
    push_slot(
        &voice_cfg.openai_api_key_env,
        "voice",
        "Dedicated OpenAI Voice STT API key",
        "voice.openai".to_string(),
    );
    push_slot(
        &voice_cfg.custom_api_key_env,
        "voice",
        "Dedicated custom OpenAI-compatible Voice STT API key",
        "voice.custom_openai".to_string(),
    );

    // Notifications
    let notifications = rt.notifications_config();
    if !notifications.teams_webhook_url_env.trim().is_empty() {
        push_slot(
            &notifications.teams_webhook_url_env,
            "notification",
            "Microsoft Teams incoming webhook URL",
            "notifications.teams".to_string(),
        );
    }

    // Security
    if !rt.cfg.security.api_token_env.trim().is_empty() {
        push_slot(
            &rt.cfg.security.api_token_env,
            "security",
            "Bearer token protecting /api/* and /ws",
            "security.api_token".to_string(),
        );
    }
    if !rt.cfg.security.inbox_secret_env.trim().is_empty() {
        push_slot(
            &rt.cfg.security.inbox_secret_env,
            "security",
            "Shared secret validating POST /api/inbox/:source",
            "security.inbox_secret".to_string(),
        );
    }

    // MCP server `${secret:...}` / `${env:...}` references
    for (secret_name, server_name) in rt.mcp_store.collect_secret_references() {
        push_slot(
            &secret_name,
            "mcp",
            &format!("Referenced by MCP server `{server_name}`"),
            format!("mcp.{server_name}"),
        );
    }

    slots
}

async fn list_secrets(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    let slots = collect_known_secret_slots(&rt);
    Json(rt.secrets.status_response(slots))
}

async fn upsert_secret(
    State(rt): State<Arc<AgentRuntime>>,
    Path(raw_name): Path<String>,
    Json(req): Json<UpsertSecretRequest>,
) -> impl IntoResponse {
    let name = match validate_secret_name(&raw_name) {
        Ok(n) => n,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };
    if req.value.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "secret value must not be empty" })),
        )
            .into_response();
    }
    if !rt.secrets.is_vault_writable() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": format!(
                    "encrypted secrets vault is unavailable ({}): {}",
                    rt.secrets.backend_kind().as_str(),
                    rt.secrets.backend_detail()
                )
            })),
        )
            .into_response();
    }

    let slots = collect_known_secret_slots(&rt);
    let matched_slot = slots.iter().find(|s| s.name == name);
    let scope = req
        .scope
        .as_deref()
        .map(normalize_scope)
        .unwrap_or_else(|| {
            matched_slot
                .map(|s| s.scope.clone())
                .unwrap_or_else(|| infer_scope_for_key(&name).to_string())
        });
    let description = req
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            matched_slot
                .map(|s| s.description.clone())
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| default_description_for_key(&name).to_string())
        });

    if let Err(err) = rt.secrets.set_secret(&name, &req.value, &scope, &description) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response();
    }

    if scope == "provider" {
        rt.providers.invalidate_discovered_models("copilot");
    }

    rt.bus.publish_ephemeral(BusEvent::new(
        "control_plane.voice_updated",
        EventKind::CustomTopic,
        None,
        None,
        None,
        CorrelationContext::root(),
        json!({ "source": "secrets_api", "action": "upsert", "secret": name }),
    ));

    let summary = rt.secrets.summary_for_name(&name, &slots);
    (StatusCode::OK, Json(summary)).into_response()
}

async fn delete_secret(
    State(rt): State<Arc<AgentRuntime>>,
    Path(raw_name): Path<String>,
) -> impl IntoResponse {
    let name = match validate_secret_name(&raw_name) {
        Ok(n) => n,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    match rt.secrets.delete_secret(&name) {
        Ok(true) => {
            rt.providers.invalidate_discovered_models("copilot");
            rt.bus.publish_ephemeral(BusEvent::new(
                "control_plane.voice_updated",
                EventKind::CustomTopic,
                None,
                None,
                None,
                CorrelationContext::root(),
                json!({ "source": "secrets_api", "action": "delete", "secret": name }),
            ));
            (
                StatusCode::OK,
                Json(json!({ "deleted": true, "name": name })),
            )
                .into_response()
        }
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "deleted": false,
                "name": name,
                "error": format!("secret `{name}` is not stored in vault")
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

async fn import_dotenv_secrets(
    State(rt): State<Arc<AgentRuntime>>,
    body: Option<Json<ImportDotenvRequest>>,
) -> impl IntoResponse {
    let req = body.map(|Json(v)| v).unwrap_or(ImportDotenvRequest {
        scrub_dotenv: true,
    });
    if !rt.secrets.is_vault_writable() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": format!(
                    "encrypted secrets vault is unavailable ({}): {}",
                    rt.secrets.backend_kind().as_str(),
                    rt.secrets.backend_detail()
                )
            })),
        )
            .into_response();
    }

    let mut extra_keys = collect_configured_secret_names(&rt.cfg);
    let voice_cfg = rt.voice_config();
    for vkey in [
        voice_cfg.azure_api_key_env,
        voice_cfg.openai_api_key_env,
        voice_cfg.gemini_api_key_env,
        voice_cfg.custom_api_key_env,
    ] {
        let trimmed = vkey.trim().to_string();
        if !trimmed.is_empty() && !extra_keys.contains(&trimmed) {
            extra_keys.push(trimmed);
        }
    }
    for (secret_name, _) in rt.mcp_store.collect_secret_references() {
        if !extra_keys.contains(&secret_name) {
            extra_keys.push(secret_name);
        }
    }

    match rt.secrets.import_dotenv(req.scrub_dotenv, &extra_keys) {
        Ok(res) => {
            if !res.imported.is_empty() {
                rt.providers.invalidate_discovered_models("copilot");
                rt.bus.publish_ephemeral(BusEvent::new(
                    "control_plane.voice_updated",
                    EventKind::CustomTopic,
                    None,
                    None,
                    None,
                    CorrelationContext::root(),
                    json!({ "source": "secrets_api", "action": "import_dotenv" }),
                ));
            }
            (StatusCode::OK, Json(res)).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::EventBus;
    use crate::db::Database;
    use crate::harness::copilot::CopilotSdkHarness;
    use crate::mcp_store::McpStore;
    use crate::secrets::{load_non_sensitive_dotenv, SecretStore};
    use crate::wiki::KnowledgeBase;
    use axum::body::Body;
    use axum::http::{Method, Request};
    use http_body_util::BodyExt;
    use jarvis_core::JarvisConfig;
    use std::sync::RwLock as StdRwLock;
    use tower::ServiceExt;
    use uuid::Uuid;

    fn build_test_router(
        dotenv_contents: Option<&str>,
    ) -> (Router, Arc<AgentRuntime>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("jarvis-api-secrets-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let dotenv_path = dir.join(".env");
        if let Some(content) = dotenv_contents {
            fs::write(&dotenv_path, content).unwrap();
        }

        let mut cfg = JarvisConfig::default();
        cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
        cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
        cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();
        cfg.providers.copilot.mock_mode = true;

        let db = Arc::new(Database::open(std::path::Path::new(&cfg.daemon.db_path)).unwrap());
        let isolated = if dotenv_path.exists() {
            load_non_sensitive_dotenv(&dotenv_path, &collect_configured_secret_names(&cfg))
        } else {
            HashMap::new()
        };
        let key = [0x42u8; 32];
        let secrets = Arc::new(SecretStore::new_with_key(
            Arc::clone(&db),
            key,
            true,
            dotenv_path,
            isolated,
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
        let rt = Arc::new(
            AgentRuntime::new_with_copilot_cfg(
                cfg,
                db,
                bus,
                harness,
                live_copilot,
                mcp_store,
                secrets,
                kb,
                Vec::new(),
            )
            .with_config_path(dir.join("jarvis.toml")),
        );
        let router = build_router(Arc::clone(&rt));
        (router, rt, dir)
    }

    async fn read_body_string(resp: axum::response::Response) -> String {
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn secrets_api_write_only_crud_and_never_returns_plaintext() {
        let (app, _rt, dir) = build_test_router(None);
        let plaintext_secret = "AIzaUltraSensitiveApiKey99887766";

        // 1. PUT /api/secrets/CUSTOM_PROVIDER_KEY
        let put_req = Request::builder()
            .method(Method::PUT)
            .uri("/api/secrets/CUSTOM_PROVIDER_KEY")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "value": plaintext_secret,
                    "scope": "provider",
                    "description": "Custom provider key"
                })
                .to_string(),
            ))
            .unwrap();
        let put_resp = app.clone().oneshot(put_req).await.unwrap();
        assert_eq!(put_resp.status(), StatusCode::OK);
        let put_body = read_body_string(put_resp).await;
        assert!(
            !put_body.contains(plaintext_secret),
            "PUT /api/secrets response must NEVER include plaintext secret"
        );
        let put_json: serde_json::Value = serde_json::from_str(&put_body).unwrap();
        assert_eq!(put_json["name"], "CUSTOM_PROVIDER_KEY");
        assert_eq!(put_json["scope"], "provider");
        assert_eq!(put_json["source"], "vault");
        assert_eq!(put_json["configured"], true);
        assert_eq!(put_json["stored_in_vault"], true);
        assert_eq!(put_json["masked_hint"], "AIza••••7766");

        // 2. GET /api/secrets lists it and never returns plaintext
        let get_req = Request::builder()
            .method(Method::GET)
            .uri("/api/secrets")
            .body(Body::empty())
            .unwrap();
        let get_resp = app.clone().oneshot(get_req).await.unwrap();
        assert_eq!(get_resp.status(), StatusCode::OK);
        let get_body = read_body_string(get_resp).await;
        assert!(
            !get_body.contains(plaintext_secret),
            "GET /api/secrets response must NEVER include plaintext secret"
        );
        let get_json: serde_json::Value = serde_json::from_str(&get_body).unwrap();
        assert_eq!(get_json["backend_healthy"], true);
        assert_eq!(get_json["scrub_subprocess_env"], true);
        let secrets_arr = get_json["secrets"].as_array().unwrap();
        let entry = secrets_arr
            .iter()
            .find(|s| s["name"] == "CUSTOM_PROVIDER_KEY")
            .expect("stored secret present in listing");
        assert_eq!(entry["source"], "vault");
        assert_eq!(entry["masked_hint"], "AIza••••7766");

        // 3. Invalid name / empty value rejected with 400
        let bad_req = Request::builder()
            .method(Method::PUT)
            .uri("/api/secrets/CUSTOM_PROVIDER_KEY")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "value": "   " }).to_string()))
            .unwrap();
        let bad_resp = app.clone().oneshot(bad_req).await.unwrap();
        assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

        // 4. DELETE /api/secrets/CUSTOM_PROVIDER_KEY
        let del_req = Request::builder()
            .method(Method::DELETE)
            .uri("/api/secrets/CUSTOM_PROVIDER_KEY")
            .body(Body::empty())
            .unwrap();
        let del_resp = app.clone().oneshot(del_req).await.unwrap();
        assert_eq!(del_resp.status(), StatusCode::OK);
        let del_json: serde_json::Value =
            serde_json::from_str(&read_body_string(del_resp).await).unwrap();
        assert_eq!(del_json["deleted"], true);
        assert_eq!(del_json["name"], "CUSTOM_PROVIDER_KEY");

        crate::redact::set_runtime_secrets(Vec::new());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn secrets_api_import_dotenv_and_live_api_token_rotation() {
        let secret_key = format!("JARVIS_IMPORT_TEST_API_KEY_{}", Uuid::new_v4().simple());
        let dotenv = format!("# Demo\n{secret_key}=sk-imported-value-123456\n");
        let (app, rt, dir) = build_test_router(Some(&dotenv));

        // Import and scrub .env via HTTP endpoint
        let imp_req = Request::builder()
            .method(Method::POST)
            .uri("/api/secrets/import-dotenv")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "scrub_dotenv": true }).to_string()))
            .unwrap();
        let imp_resp = app.clone().oneshot(imp_req).await.unwrap();
        assert_eq!(imp_resp.status(), StatusCode::OK);
        let imp_body = read_body_string(imp_resp).await;
        assert!(!imp_body.contains("sk-imported-value-123456"));
        let imp_json: serde_json::Value = serde_json::from_str(&imp_body).unwrap();
        assert_eq!(imp_json["scrubbed_dotenv"], true);
        assert!(imp_json["imported"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(secret_key.as_str())));

        // Live API bearer token set in vault takes effect immediately on auth middleware
        rt.secrets
            .set_secret(
                &rt.cfg.security.api_token_env,
                "live-rotated-api-token-9999",
                "security",
                "API token",
            )
            .unwrap();

        let unauth_req = Request::builder()
            .method(Method::GET)
            .uri("/api/secrets")
            .body(Body::empty())
            .unwrap();
        let unauth_resp = app.clone().oneshot(unauth_req).await.unwrap();
        assert_eq!(unauth_resp.status(), StatusCode::UNAUTHORIZED);

        let auth_req = Request::builder()
            .method(Method::GET)
            .uri("/api/secrets")
            .header("authorization", "Bearer live-rotated-api-token-9999")
            .body(Body::empty())
            .unwrap();
        let auth_resp = app.clone().oneshot(auth_req).await.unwrap();
        assert_eq!(auth_resp.status(), StatusCode::OK);

        crate::redact::set_runtime_secrets(Vec::new());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn voice_settings_patch_round_trip_and_live_secret_activation() {
        let (app, rt, dir) = build_test_router(None);
        let mut bus_rx = rt.bus.subscribe();

        // 1. GET /api/secrets includes purpose-named Voice slots in "voice" scope
        let secrets_req = Request::builder()
            .method(Method::GET)
            .uri("/api/secrets")
            .body(Body::empty())
            .unwrap();
        let secrets_resp = app.clone().oneshot(secrets_req).await.unwrap();
        assert_eq!(secrets_resp.status(), StatusCode::OK);
        let secrets_json: serde_json::Value =
            serde_json::from_str(&read_body_string(secrets_resp).await).unwrap();
        let secrets_arr = secrets_json["secrets"].as_array().unwrap();
        for expected_key in [
            "VOICE_AZURE_OPENAI_API_KEY",
            "VOICE_OPENAI_API_KEY",
            "VOICE_GEMINI_API_KEY",
            "VOICE_CUSTOM_API_KEY",
        ] {
            let slot = secrets_arr
                .iter()
                .find(|s| s["name"] == expected_key)
                .unwrap_or_else(|| panic!("expected voice secret slot `{expected_key}`"));
            assert_eq!(slot["scope"], "voice");
        }

        // 2. PATCH /api/settings with Azure OpenAI + Custom Voice + UX settings
        let patch_req = Request::builder()
            .method(Method::PATCH)
            .uri("/api/settings")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "voice": {
                        "stt_provider": "auto",
                        "azure_endpoint": "https://demo-res.openai.azure.com",
                        "azure_deployment": "whisper",
                        "azure_api_version": "2024-06-01",
                        "azure_api_key_env": "VOICE_AZURE_OPENAI_API_KEY",
                        "openai_base_url": "https://api.openai.com/v1",
                        "openai_stt_model": "gpt-4o-mini-transcribe",
                        "gemini_stt_model": "gemini-2.5-flash",
                        "custom_label": "Local Speaches",
                        "custom_base_url": "http://127.0.0.1:8000/v1",
                        "custom_stt_model": "Systran/faster-whisper-small",
                        "whisper_cli_path": "C:/tools/whisper-cli.exe",
                        "auto_send_after_dictation": true,
                        "auto_speak_responses": true,
                        "silence_timeout_ms": 1750
                    }
                })
                .to_string(),
            ))
            .unwrap();
        let patch_resp = app.clone().oneshot(patch_req).await.unwrap();
        assert_eq!(patch_resp.status(), StatusCode::OK);
        let patch_json: serde_json::Value =
            serde_json::from_str(&read_body_string(patch_resp).await).unwrap();
        assert_eq!(patch_json["voice"]["stt_provider"], "auto");
        assert_eq!(
            patch_json["voice"]["azure_endpoint"],
            "https://demo-res.openai.azure.com"
        );
        assert_eq!(patch_json["voice"]["azure_deployment"], "whisper");
        assert_eq!(patch_json["voice"]["azure_api_version"], "2024-06-01");
        assert_eq!(
            patch_json["voice"]["azure_api_key_env"],
            "VOICE_AZURE_OPENAI_API_KEY"
        );
        assert_eq!(patch_json["voice"]["azure_api_key_configured"], false);
        assert_eq!(
            patch_json["voice"]["openai_stt_model"],
            "gpt-4o-mini-transcribe"
        );
        assert_eq!(patch_json["voice"]["custom_label"], "Local Speaches");
        assert_eq!(
            patch_json["voice"]["custom_base_url"],
            "http://127.0.0.1:8000/v1"
        );
        assert_eq!(
            patch_json["voice"]["whisper_cli_path"],
            "C:/tools/whisper-cli.exe"
        );
        assert_eq!(patch_json["voice"]["auto_send_after_dictation"], true);
        assert_eq!(patch_json["voice"]["auto_speak_responses"], true);
        assert_eq!(patch_json["voice"]["silence_timeout_ms"], 1750);

        // Verify persisted to jarvis.toml on disk
        let saved_cfg = JarvisConfig::load_raw(&dir.join("jarvis.toml")).unwrap();
        assert_eq!(
            saved_cfg.voice.azure_endpoint,
            "https://demo-res.openai.azure.com"
        );
        assert_eq!(saved_cfg.voice.azure_deployment, "whisper");
        assert_eq!(saved_cfg.voice.custom_label, "Local Speaches");
        assert_eq!(saved_cfg.voice.silence_timeout_ms, 1750);

        // Verify ephemeral control_plane.voice_updated event emitted on PATCH
        let mut saw_voice_event = false;
        while let Ok(evt) = bus_rx.try_recv() {
            if evt.topic == "control_plane.voice_updated" {
                saw_voice_event = true;
            }
        }
        assert!(
            saw_voice_event,
            "PATCH /api/settings with voice must emit control_plane.voice_updated"
        );

        // 3. Before Azure secret is set, local keyless custom_openai is available, Azure is not
        let status_before_req = Request::builder()
            .method(Method::GET)
            .uri("/api/voice/status")
            .body(Body::empty())
            .unwrap();
        let status_before_resp = app.clone().oneshot(status_before_req).await.unwrap();
        assert_eq!(status_before_resp.status(), StatusCode::OK);
        let status_before: serde_json::Value =
            serde_json::from_str(&read_body_string(status_before_resp).await).unwrap();
        assert_eq!(status_before["azure_openai_available"], false);
        assert_eq!(status_before["custom_openai_available"], true);
        assert_eq!(status_before["stt_available"], true);

        // 4. Adding VOICE_AZURE_OPENAI_API_KEY via Secrets API immediately flips Azure Voice to ready
        let azure_secret = "az-voice-secret-live-9876543210";
        let put_secret_req = Request::builder()
            .method(Method::PUT)
            .uri("/api/secrets/VOICE_AZURE_OPENAI_API_KEY")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "value": azure_secret,
                    "scope": "voice",
                    "description": "Azure OpenAI Voice STT key"
                })
                .to_string(),
            ))
            .unwrap();
        let put_secret_resp = app.clone().oneshot(put_secret_req).await.unwrap();
        assert_eq!(put_secret_resp.status(), StatusCode::OK);
        let put_secret_body = read_body_string(put_secret_resp).await;
        assert!(!put_secret_body.contains(azure_secret));
        let put_secret_json: serde_json::Value = serde_json::from_str(&put_secret_body).unwrap();
        assert_eq!(put_secret_json["scope"], "voice");
        assert_eq!(put_secret_json["configured"], true);

        // Secret upsert must also emit control_plane.voice_updated
        let mut saw_secret_voice_event = false;
        while let Ok(evt) = bus_rx.try_recv() {
            if evt.topic == "control_plane.voice_updated" {
                saw_secret_voice_event = true;
            }
        }
        assert!(
            saw_secret_voice_event,
            "PUT /api/secrets must emit control_plane.voice_updated"
        );

        // GET /api/voice/status now reports azure_openai as active (top priority in auto mode)
        let status_after_req = Request::builder()
            .method(Method::GET)
            .uri("/api/voice/status")
            .body(Body::empty())
            .unwrap();
        let status_after_resp = app.clone().oneshot(status_after_req).await.unwrap();
        assert_eq!(status_after_resp.status(), StatusCode::OK);
        let status_after: serde_json::Value =
            serde_json::from_str(&read_body_string(status_after_resp).await).unwrap();
        assert_eq!(status_after["azure_openai_available"], true);
        assert_eq!(status_after["active_provider"], "azure_openai");
        assert_eq!(status_after["stt_available"], true);

        // GET /api/settings reflects configured=true and NEVER leaks the plaintext secret
        let get_settings_req = Request::builder()
            .method(Method::GET)
            .uri("/api/settings")
            .body(Body::empty())
            .unwrap();
        let get_settings_resp = app.clone().oneshot(get_settings_req).await.unwrap();
        assert_eq!(get_settings_resp.status(), StatusCode::OK);
        let get_settings_body = read_body_string(get_settings_resp).await;
        assert!(
            !get_settings_body.contains(azure_secret),
            "GET /api/settings must NEVER leak plaintext secret"
        );
        let get_settings_json: serde_json::Value =
            serde_json::from_str(&get_settings_body).unwrap();
        assert_eq!(get_settings_json["voice"]["azure_api_key_configured"], true);
        assert_eq!(get_settings_json["voice"]["active_provider"], "azure_openai");
        assert_eq!(get_settings_json["voice"]["stt_available"], true);

        // 5. Clearing whisper_cli_path with null and rejecting invalid stt_provider
        let clear_req = Request::builder()
            .method(Method::PATCH)
            .uri("/api/settings")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "voice": { "whisper_cli_path": null } }).to_string(),
            ))
            .unwrap();
        let clear_resp = app.clone().oneshot(clear_req).await.unwrap();
        assert_eq!(clear_resp.status(), StatusCode::OK);
        let clear_json: serde_json::Value =
            serde_json::from_str(&read_body_string(clear_resp).await).unwrap();
        assert!(clear_json["voice"]["whisper_cli_path"].is_null());

        let bad_provider_req = Request::builder()
            .method(Method::PATCH)
            .uri("/api/settings")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "voice": { "stt_provider": "invalid_engine" } }).to_string(),
            ))
            .unwrap();
        let bad_provider_resp = app.clone().oneshot(bad_provider_req).await.unwrap();
        assert_eq!(bad_provider_resp.status(), StatusCode::BAD_REQUEST);

        crate::redact::set_runtime_secrets(Vec::new());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn voice_keys_are_strictly_isolated_from_chat_llm_keys() {
        let (app, _rt, dir) = build_test_router(None);

        // 1. Verify Voice secret slot descriptions never advertise fallback to chat LLM keys.
        let secrets_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/secrets")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(secrets_resp.status(), StatusCode::OK);
        let secrets_json: serde_json::Value =
            serde_json::from_str(&read_body_string(secrets_resp).await).unwrap();
        let secrets_arr = secrets_json["secrets"].as_array().unwrap();
        for key in ["VOICE_GEMINI_API_KEY", "VOICE_OPENAI_API_KEY"] {
            let slot = secrets_arr
                .iter()
                .find(|s| s["name"] == key)
                .unwrap_or_else(|| panic!("expected secret slot `{key}`"));
            let desc = slot["description"].as_str().unwrap_or("");
            assert!(
                !desc.to_ascii_lowercase().contains("falls back"),
                "`{key}` slot description must not mention chat fallback: `{desc}`"
            );
        }

        // 2. Store Chat LLM keys (GEMINI_API_KEY & JARVIS_OPENAI_API_KEY) in the vault.
        for (name, val) in [
            ("GEMINI_API_KEY", "AIzaChatGeminiOnlyKey998877"),
            ("JARVIS_OPENAI_API_KEY", "sk-chat-openai-only-998877"),
        ] {
            let put_resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(Method::PUT)
                        .uri(format!("/api/secrets/{name}"))
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({
                                "value": val,
                                "scope": "provider",
                                "description": "Chat LLM key"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(put_resp.status(), StatusCode::OK);
        }

        // 3. Configure Azure OpenAI Voice using a full Target URI (with empty azure_deployment).
        let patch_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PATCH)
                    .uri("/api/settings")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "voice": {
                                "stt_provider": "auto",
                                "azure_endpoint": "https://demo-res.openai.azure.com/openai/deployments/whisper/audio/transcriptions?api-version=2024-06-01",
                                "azure_deployment": ""
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(patch_resp.status(), StatusCode::OK);
        let patch_json: serde_json::Value =
            serde_json::from_str(&read_body_string(patch_resp).await).unwrap();

        // Chat LLM keys MUST NOT mark Gemini Voice or OpenAI Voice as configured.
        assert_eq!(patch_json["voice"]["gemini_api_key_configured"], false);
        assert_eq!(patch_json["voice"]["openai_api_key_configured"], false);
        assert_eq!(patch_json["voice"]["azure_api_key_configured"], false);

        let status_before_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/voice/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(status_before_resp.status(), StatusCode::OK);
        let status_before: serde_json::Value =
            serde_json::from_str(&read_body_string(status_before_resp).await).unwrap();
        assert_eq!(status_before["gemini_stt_available"], false);
        assert_eq!(status_before["openai_stt_available"], false);
        assert_eq!(status_before["azure_openai_available"], false);

        // 4. Setting a placeholder Azure Voice key keeps Azure unavailable.
        let placeholder_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/secrets/VOICE_AZURE_OPENAI_API_KEY")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "value": "sk-your-key-here", "scope": "voice" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(placeholder_resp.status(), StatusCode::OK);

        let status_placeholder_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/voice/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status_placeholder: serde_json::Value =
            serde_json::from_str(&read_body_string(status_placeholder_resp).await).unwrap();
        assert_eq!(status_placeholder["azure_openai_available"], false);

        // 5. Setting a real VOICE_AZURE_OPENAI_API_KEY activates Azure (via Target URI) while Gemini/OpenAI stay false.
        let real_azure_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/secrets/VOICE_AZURE_OPENAI_API_KEY")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "value": "az-real-voice-secret-998877", "scope": "voice" })
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(real_azure_resp.status(), StatusCode::OK);

        let status_azure_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/voice/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status_azure: serde_json::Value =
            serde_json::from_str(&read_body_string(status_azure_resp).await).unwrap();
        assert_eq!(status_azure["azure_openai_available"], true);
        assert_eq!(status_azure["gemini_stt_available"], false);
        assert_eq!(status_azure["openai_stt_available"], false);
        assert_eq!(status_azure["active_provider"], "azure_openai");
        assert_eq!(status_azure["stt_available"], true);

        // 6. Setting dedicated VOICE_GEMINI_API_KEY and VOICE_OPENAI_API_KEY activates them.
        for (name, val) in [
            ("VOICE_GEMINI_API_KEY", "AIzaDedicatedVoiceGemini12345"),
            ("VOICE_OPENAI_API_KEY", "sk-dedicated-voice-openai-12345"),
        ] {
            let put_resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(Method::PUT)
                        .uri(format!("/api/secrets/{name}"))
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({ "value": val, "scope": "voice" }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(put_resp.status(), StatusCode::OK);
        }

        let final_settings_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/settings")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let final_settings: serde_json::Value =
            serde_json::from_str(&read_body_string(final_settings_resp).await).unwrap();
        assert_eq!(final_settings["voice"]["gemini_api_key_configured"], true);
        assert_eq!(final_settings["voice"]["openai_api_key_configured"], true);
        assert_eq!(final_settings["voice"]["azure_api_key_configured"], true);

        crate::redact::set_runtime_secrets(Vec::new());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn today_briefing_aggregates_runs_swarms_wiki_and_latest_briefing() {
        let (app, rt, dir) = build_test_router(None);
        let briefing_text = "# Morning Briefing\n\n## Top Priorities\n- Ship the Today Command Center\n- Review the Personal Knowledge Base compile backlog\n";

        // Completed daily-briefing run with assistant output
        let t1 = rt.db.create_thread("daily-briefing", "Briefing").unwrap();
        let run1 = rt
            .db
            .create_run("daily-briefing", &t1.id, "corr-1", "schedule")
            .unwrap();
        rt.db
            .append_message(&t1.id, "assistant", briefing_text, None, None)
            .unwrap();
        rt.db
            .update_run(&run1.id, RunStatus::Completed, 1, None)
            .unwrap();

        // Completed jarvis run (excluded) + failed jarvis run (included with error preview)
        let t2 = rt.db.create_thread("jarvis", "Chat").unwrap();
        let ok_jarvis = rt.db.create_run("jarvis", &t2.id, "corr-2", "manual").unwrap();
        rt.db
            .update_run(&ok_jarvis.id, RunStatus::Completed, 1, None)
            .unwrap();
        let failed_jarvis = rt.db.create_run("jarvis", &t2.id, "corr-3", "manual").unwrap();
        rt.db
            .update_run(
                &failed_jarvis.id,
                RunStatus::Failed,
                1,
                Some("boom: provider unavailable".to_string()),
            )
            .unwrap();

        let swarm = rt
            .db
            .create_swarm("Ship Today", "Build Today view", None, None)
            .unwrap();

        rt.kb
            .write_wiki_page(
                "wiki/projects/today.md",
                "---\ntitle: Today Command Center\nsummary: Proactive daily cockpit.\n---\n\n# Today\n\nSee [[overview]].\n",
                None,
            )
            .unwrap();
        rt.kb
            .ingest_raw_source("Loose Zebra Note", None, "unreferenced zebra content")
            .unwrap();

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/today")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = read_body_string(resp).await;
        let today: TodayBriefingResponse = serde_json::from_str(&body).unwrap();

        assert!(today.pending_approvals.is_empty());
        assert!(today.pending_clarifications.is_empty());
        assert_eq!(today.recent_runs.len(), 2);
        let briefing_item = today
            .recent_runs
            .iter()
            .find(|r| r.run_id == run1.id)
            .expect("daily-briefing run listed");
        assert_eq!(briefing_item.status, "completed");
        assert!(briefing_item.summary.starts_with("# Morning Briefing ## Top Priorities"));
        assert!(briefing_item.summary.chars().count() <= 240);
        let failed_item = today
            .recent_runs
            .iter()
            .find(|r| r.run_id == failed_jarvis.id)
            .expect("failed jarvis run listed");
        assert_eq!(failed_item.agent_name, "Jarvis");
        assert_eq!(failed_item.summary, "boom: provider unavailable");
        assert!(!today.recent_runs.iter().any(|r| r.run_id == ok_jarvis.id));

        assert!(today.upcoming_automations.is_empty());
        assert_eq!(today.active_swarms.len(), 1);
        assert_eq!(today.active_swarms[0].id, swarm.id);
        assert!(today
            .recent_wiki_pages
            .iter()
            .any(|p| p.path == "wiki/projects/today.md" && p.category == "projects"));
        assert!(today.recent_wiki_pages.len() <= 6);
        assert!(today.uncompiled_raw_count >= 1);

        assert!(today.latest_briefing.available);
        assert_eq!(today.latest_briefing.run_id.as_deref(), Some(run1.id.as_str()));
        assert_eq!(today.latest_briefing.thread_id.as_deref(), Some(t1.id.as_str()));
        assert!(today.latest_briefing.generated_at.is_some());
        assert_eq!(
            today.latest_briefing.content.as_deref(),
            Some(briefing_text)
        );

        // Auto-archive: substantive briefing is archived once into raw/, short output is skipped
        let completed_run = rt.db.get_run(&run1.id).unwrap().unwrap();
        rt.maybe_archive_daily_briefing(&completed_run);
        rt.maybe_archive_daily_briefing(&completed_run);
        let date = chrono::Utc::now().format("%Y-%m-%d").to_string();
        let archived_rel = format!("raw/{date}-daily-briefing.md");
        let archived = fs::read_to_string(dir.join("knowledge").join(&archived_rel)).unwrap();
        assert!(archived.contains("Ship the Today Command Center"));
        assert!(archived.contains(&format!("run {}", run1.id)));
        let log_md = fs::read_to_string(dir.join("knowledge").join("log.md")).unwrap();
        assert_eq!(log_md.matches("] archive | Daily Briefing").count(), 1);

        let t3 = rt.db.create_thread("daily-briefing", "Short").unwrap();
        let short_run = rt
            .db
            .create_run("daily-briefing", &t3.id, "corr-4", "schedule")
            .unwrap();
        rt.db
            .append_message(&t3.id, "assistant", "Nothing new today.", None, None)
            .unwrap();
        let short_rec = rt.db.get_run(&short_run.id).unwrap().unwrap();
        fs::remove_file(dir.join("knowledge").join(&archived_rel)).unwrap();
        rt.maybe_archive_daily_briefing(&short_rec);
        assert!(!dir.join("knowledge").join(&archived_rel).exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn kb_capture_saves_raw_source_with_provenance() {
        let (app, rt, dir) = build_test_router(None);
        let mut events = rt.bus.subscribe();

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/kb/capture")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "title": "Deploy Checklist Idea",
                            "content": "Always run cargo check before shipping.",
                            "category": "projects",
                            "thread_id": "thread-abc"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let cap: CaptureToWikiResponse =
            serde_json::from_str(&read_body_string(resp).await).unwrap();
        assert!(cap.saved_path.starts_with("raw/"));
        assert!(cap.saved_path.ends_with("deploy-checklist-idea.md"));
        assert!(!cap.compiled);
        assert_eq!(cap.compile_run_id, None);
        assert_eq!(cap.compile_thread_id, None);

        let saved = fs::read_to_string(dir.join("knowledge").join(&cap.saved_path)).unwrap();
        assert!(saved.contains("source: \"jarvis-thread:thread-abc\""));
        assert!(saved.contains("**Suggested category:** `projects`"));
        assert!(saved.contains("Always run cargo check before shipping."));

        let evt = events.try_recv().expect("kb_updated event broadcast");
        assert_eq!(evt.topic, "control_plane.kb_updated");
        assert_eq!(evt.payload["path"], cap.saved_path);

        let bad = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/kb/capture")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "title": "x", "content": "  " }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn completing_swarm_archives_digest_into_raw_once() {
        let (_app, rt, dir) = build_test_router(None);
        let swarm = rt
            .db
            .create_swarm("Wave One", "Build Today + Wiki backend", None, None)
            .unwrap();
        rt.db
            .post_swarm_message(
                &swarm.id,
                "chief-backend",
                &["coordinator".to_string()],
                "@coordinator [done] Landed /api/today and /api/kb/capture",
                "done",
            )
            .unwrap();

        crate::swarm::update_swarm_status(&rt, &swarm.id, "completed")
            .await
            .unwrap()
            .unwrap();
        crate::swarm::update_swarm_status(&rt, &swarm.id, "completed")
            .await
            .unwrap();

        let ov = rt.kb.overview().unwrap();
        let archived: Vec<_> = ov
            .raw_sources
            .iter()
            .filter(|r| r.path.contains("swarm-wave-one"))
            .collect();
        assert_eq!(archived.len(), 1);
        let content = fs::read_to_string(dir.join("knowledge").join(&archived[0].path)).unwrap();
        assert!(content.contains("Swarm Outcome: Wave One"));
        assert!(content.contains("Build Today + Wiki backend"));
        assert!(content.contains("Landed /api/today and /api/kb/capture"));
        assert!(content.contains(&format!("source: \"swarm:{}\"", swarm.id)));

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn tasks_rest_api_and_today_briefing_integration() {
        let (app, _rt, dir) = build_test_router(None);

        // Create tasks via POST /api/tasks (batch)
        let create_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/tasks")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "tasks": [
                                { "title": "Ship release notes", "priority": "high", "due_at": "2026-01-01T09:00:00Z", "project": "Release" },
                                { "title": "Organize bookmarks", "priority": "low" }
                            ]
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_resp.status(), StatusCode::OK);
        let create_body = axum::body::to_bytes(create_resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let created_json: serde_json::Value = serde_json::from_slice(&create_body).unwrap();
        let created_arr = created_json["created"].as_array().unwrap();
        assert_eq!(created_arr.len(), 2);
        let first_id = created_arr[0]["id"].as_str().unwrap().to_string();

        // Single task via POST /api/tasks
        let single_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/tasks")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "title": "Follow up with Alex" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(single_resp.status(), StatusCode::OK);

        // GET /api/today includes pending_tasks and task_summary
        let today_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/today")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(today_resp.status(), StatusCode::OK);
        let today_body = axum::body::to_bytes(today_resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let today_json: serde_json::Value = serde_json::from_slice(&today_body).unwrap();
        assert_eq!(today_json["task_summary"]["open"], 3);
        assert_eq!(today_json["task_summary"]["overdue"], 1);
        assert_eq!(today_json["pending_tasks"].as_array().unwrap().len(), 3);

        // PATCH /api/tasks/:id marks done
        let patch_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PATCH)
                    .uri(format!("/api/tasks/{first_id}"))
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "status": "done" }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(patch_resp.status(), StatusCode::OK);
        let patch_body = axum::body::to_bytes(patch_resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let patched_json: serde_json::Value = serde_json::from_slice(&patch_body).unwrap();
        assert_eq!(patched_json["status"], "done");
        assert!(patched_json["completed_at"].is_string());

        // GET /api/tasks?no_due_date=true
        let list_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/tasks?no_due_date=true")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(list_resp.status(), StatusCode::OK);
        let list_body = axum::body::to_bytes(list_resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let list_json: serde_json::Value = serde_json::from_slice(&list_body).unwrap();
        assert_eq!(list_json["tasks"].as_array().unwrap().len(), 2);
        assert_eq!(list_json["summary"]["completed"], 1);

        // DELETE /api/tasks/:id
        let del_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri(format!("/api/tasks/{first_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_resp.status(), StatusCode::OK);
        let del_body = axum::body::to_bytes(del_resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let del_json: serde_json::Value = serde_json::from_slice(&del_body).unwrap();
        assert_eq!(del_json["deleted"], true);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn event_recipes_and_test_event_matched_agent_detection() {
        let (app, rt, dir) = build_test_router(None);

        // Register an enabled wildcard event agent, an enabled watch-folder agent, and a disabled event agent
        {
            let mut guard = rt.agents.write().unwrap();
            guard.insert(
                "outlook-triage".to_string(),
                AgentDefinition {
                    meta: AgentFrontmatter {
                        id: "outlook-triage".to_string(),
                        name: "Outlook Triage".to_string(),
                        version: "1.0.0".to_string(),
                        description: "Triages incoming Outlook emails".to_string(),
                        enabled: true,
                        provider: None,
                        model: None,
                        working_directory: None,
                        permission_mode: None,
                        agent_mode: None,
                        fresh_thread_per_run: Some(true),
                        max_steps: 5,
                        triggers: vec![TriggerSpec::Event {
                            topic: "inbox.outlook.*".to_string(),
                        }],
                        mcp_servers: Vec::new(),
                        tools: Vec::new(),
                        permissions: AgentPermissions::default(),
                        archived: false,
                        archived_at: None,
                        archetype: None,
                        autonomy_tier: None,
                        default_budget: None,
                        memory_scope: None,
                        tags: Vec::new(),
                        draft: false,
                        last_dry_run_at: None,
                        last_dry_run_passed: None,
                    },
                    instructions: "Triage emails".to_string(),
                    source_path: dir.join("agents/outlook-triage/AGENT.md"),
                },
            );
            guard.insert(
                "downloads-sorter".to_string(),
                AgentDefinition {
                    meta: AgentFrontmatter {
                        id: "downloads-sorter".to_string(),
                        name: "Downloads Sorter".to_string(),
                        version: "1.0.0".to_string(),
                        description: "Processes new PDFs".to_string(),
                        enabled: true,
                        provider: None,
                        model: None,
                        working_directory: None,
                        permission_mode: None,
                        agent_mode: None,
                        fresh_thread_per_run: Some(true),
                        max_steps: 5,
                        triggers: vec![TriggerSpec::WatchFolder {
                            path: dir.to_string_lossy().to_string(),
                            patterns: vec!["*.pdf".to_string()],
                            debounce_secs: Some(5),
                        }],
                        mcp_servers: Vec::new(),
                        tools: Vec::new(),
                        permissions: AgentPermissions::default(),
                        archived: false,
                        archived_at: None,
                        archetype: None,
                        autonomy_tier: None,
                        default_budget: None,
                        memory_scope: None,
                        tags: Vec::new(),
                        draft: false,
                        last_dry_run_at: None,
                        last_dry_run_passed: None,
                    },
                    instructions: "Process PDFs".to_string(),
                    source_path: dir.join("agents/downloads-sorter/AGENT.md"),
                },
            );
            guard.insert(
                "paused-listener".to_string(),
                AgentDefinition {
                    meta: AgentFrontmatter {
                        id: "paused-listener".to_string(),
                        name: "Paused Listener".to_string(),
                        version: "1.0.0".to_string(),
                        description: "Disabled".to_string(),
                        enabled: false,
                        provider: None,
                        model: None,
                        working_directory: None,
                        permission_mode: None,
                        agent_mode: None,
                        fresh_thread_per_run: Some(true),
                        max_steps: 5,
                        triggers: vec![TriggerSpec::Event {
                            topic: "inbox.**".to_string(),
                        }],
                        mcp_servers: Vec::new(),
                        tools: Vec::new(),
                        permissions: AgentPermissions::default(),
                        archived: false,
                        archived_at: None,
                        archetype: None,
                        autonomy_tier: None,
                        default_budget: None,
                        memory_scope: None,
                        tags: Vec::new(),
                        draft: false,
                        last_dry_run_at: None,
                        last_dry_run_passed: None,
                    },
                    instructions: "Paused".to_string(),
                    source_path: dir.join("agents/paused-listener/AGENT.md"),
                },
            );
        }

        // 1. GET /api/events/recipes
        let recipes_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/events/recipes")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(recipes_resp.status(), StatusCode::OK);
        let recipes: EventRecipesResponse =
            serde_json::from_str(&read_body_string(recipes_resp).await).unwrap();
        assert_eq!(recipes.inbox_secret_header, "X-Jarvis-Inbox-Secret");
        assert!(recipes.recipes.len() >= 4);
        assert_eq!(recipes.active_event_agents, vec!["outlook-triage"]);
        assert_eq!(recipes.active_watch_agents, vec!["downloads-sorter"]);

        // 2. POST /api/events/test matching wildcard agent
        let test_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/events/test")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "topic": "inbox.outlook.email_received",
                            "source": "outlook",
                            "payload": { "subject": "Hello" }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(test_resp.status(), StatusCode::OK);
        let test_out: TestEventResponse =
            serde_json::from_str(&read_body_string(test_resp).await).unwrap();
        assert!(test_out.published);
        assert!(!test_out.event_id.is_empty());
        assert_eq!(test_out.topic, "inbox.outlook.email_received");
        assert_eq!(test_out.matched_agents, vec!["outlook-triage"]);

        // 3. POST /api/events/test non-matching topic
        let miss_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/events/test")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "topic": "inbox.jira.created" }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(miss_resp.status(), StatusCode::OK);
        let miss_out: TestEventResponse =
            serde_json::from_str(&read_body_string(miss_resp).await).unwrap();
        assert!(miss_out.matched_agents.is_empty());

        // 4. POST /api/kb/librarian/run when no uncompiled raw sources exist
        let lib_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/kb/librarian/run")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(lib_resp.status(), StatusCode::OK);
        let lib_json: serde_json::Value =
            serde_json::from_str(&read_body_string(lib_resp).await).unwrap();
        assert_eq!(lib_json["triggered"], false);
        assert_eq!(lib_json["uncompiled_count"], 0);

        // 5. GET & PATCH /api/settings memory config
        let patch_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PATCH)
                    .uri("/api/settings")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "memory": {
                                "proactive_wiki_recall": false,
                                "auto_librarian_enabled": true,
                                "librarian_hour_local": 4
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(patch_resp.status(), StatusCode::OK);
        let patched: serde_json::Value =
            serde_json::from_str(&read_body_string(patch_resp).await).unwrap();
        assert_eq!(patched["memory"]["proactive_wiki_recall"], false);
        assert_eq!(patched["memory"]["auto_librarian_enabled"], true);
        assert_eq!(patched["memory"]["librarian_hour_local"], 4);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn automation_events_endpoint_filters_wildcard_and_watch_folder_triggers() {
        let (app, rt, dir) = build_test_router(None);

        let make_agent = |id: &str, triggers: Vec<TriggerSpec>| AgentDefinition {
            meta: AgentFrontmatter {
                id: id.to_string(),
                name: id.to_string(),
                version: "1.0.0".to_string(),
                description: "Test automation".to_string(),
                enabled: true,
                provider: None,
                model: None,
                working_directory: None,
                permission_mode: None,
                agent_mode: None,
                fresh_thread_per_run: Some(true),
                max_steps: 5,
                triggers,
                mcp_servers: Vec::new(),
                tools: Vec::new(),
                permissions: AgentPermissions::default(),
                archived: false,
                archived_at: None,
                archetype: None,
                autonomy_tier: None,
                default_budget: None,
                memory_scope: None,
                tags: Vec::new(),
                draft: false,
                last_dry_run_at: None,
                last_dry_run_passed: None,
            },
            instructions: "Handle event".to_string(),
            source_path: dir.join(format!("{id}.md")),
        };

        {
            let mut guard = rt.agents.write().unwrap();
            guard.insert(
                "hybrid-bot".to_string(),
                make_agent(
                    "hybrid-bot",
                    vec![
                        TriggerSpec::Event {
                            topic: "inbox.jira.*".to_string(),
                        },
                        TriggerSpec::WatchFolder {
                            path: dir.to_string_lossy().to_string(),
                            patterns: vec!["*.pdf".to_string()],
                            debounce_secs: Some(5),
                        },
                    ],
                ),
            );
        }

        // Publish matching jira events, a watch event for hybrid-bot, and unrelated noise
        for i in 0..12 {
            rt.bus
                .publish(BusEvent::new(
                    format!("inbox.jira.issue_{i}"),
                    EventKind::InboxEventReceived,
                    None,
                    None,
                    None,
                    CorrelationContext::root(),
                    json!({ "idx": i }),
                ))
                .unwrap();
        }
        rt.bus
            .publish(BusEvent::new(
                "watch.hybrid-bot",
                EventKind::InboxEventReceived,
                None,
                None,
                None,
                CorrelationContext::root(),
                json!({ "filename": "invoice.pdf" }),
            ))
            .unwrap();
        rt.bus
            .publish(BusEvent::new(
                "inbox.outlook.email",
                EventKind::InboxEventReceived,
                None,
                None,
                None,
                CorrelationContext::root(),
                json!({ "ignored": true }),
            ))
            .unwrap();
        rt.bus
            .publish(BusEvent::new(
                "watch.other-bot",
                EventKind::InboxEventReceived,
                None,
                None,
                None,
                CorrelationContext::root(),
                json!({ "ignored": true }),
            ))
            .unwrap();

        // 1. GET /api/automations/hybrid-bot/events returns newest 10 matching events
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/automations/hybrid-bot/events")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: serde_json::Value = serde_json::from_str(&read_body_string(resp).await).unwrap();
        let events = body["events"].as_array().expect("events array");
        assert_eq!(events.len(), 10);
        assert!(events.iter().any(|e| e["topic"] == "watch.hybrid-bot"));
        assert!(events
            .iter()
            .all(|e| {
                let t = e["topic"].as_str().unwrap_or("");
                t == "watch.hybrid-bot" || t.starts_with("inbox.jira.")
            }));

        // 2. Unknown automation returns 404
        let not_found = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/automations/does-not-exist/events")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(not_found.status(), StatusCode::NOT_FOUND);

        let _ = fs::remove_dir_all(&dir);
    }
}
