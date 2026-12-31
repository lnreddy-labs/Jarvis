use super::default_true_bool;
use crate::harness::HarnessAuthStatus;
use crate::mcp_store::probe_mcp_server_with_secrets;
use crate::providers::copilot_sidecar::CopilotSidecarProvider;
use crate::state::AgentRuntime;
use crate::secrets::{
    collect_configured_secret_names, default_description_for_key, infer_scope_for_key,
    normalize_scope, validate_secret_name, KnownSecretSlot,
};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use jarvis_core::config::{
    default_relay_signing_secret_env, default_slack_webhook_env, default_telegram_bot_token_env,
    default_voice_azure_api_key_env, default_voice_azure_api_version,
    default_voice_custom_api_key_env, default_voice_custom_label,
    default_voice_custom_stt_model, default_voice_gemini_api_key_env,
    default_voice_gemini_base_url, default_voice_gemini_stt_model,
    default_voice_openai_api_key_env, default_voice_openai_base_url,
    default_voice_openai_stt_model, AutonomyConfig, CopilotByokConfig, GuardrailsConfig,
    McpServerConfig, MemoryConfig, NotificationsConfig, SchedulerConfig,
};
use jarvis_core::{
    AutonomyTier, BusEvent, CorrelationContext, CreateStandingRuleRequest, EventKind,
    MissionBudget, UpdateStandingRuleRequest,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Providers
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(super) struct ProvidersQuery {
    #[serde(default)]
    refresh: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct SelectProviderRequest {
    provider: String,
    #[serde(default)]
    model: Option<String>,
}

pub(super) async fn list_providers(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<ProvidersQuery>,
) -> impl IntoResponse {
    Json(rt.providers.status_with_refresh(q.refresh).await)
}

pub(super) async fn select_provider(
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

// ---------------------------------------------------------------------------
// Settings (Live Guardrails + Autonomy + Voice + Copilot + Memory + Scheduler)
// ---------------------------------------------------------------------------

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
    relay_signing_secret_env: String,
    relay_signing_secret_configured: bool,
    slack_webhook_env: String,
    slack_webhook_configured: bool,
    telegram_bot_token_env: String,
    telegram_bot_token_configured: bool,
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
    vision: bool,
}

#[derive(Debug, Serialize)]
struct CopilotSettingsInfo {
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
    autonomy: AutonomyConfig,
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
    #[serde(default)]
    relay_enabled: Option<bool>,
    #[serde(default)]
    public_callback_base_url: Option<String>,
    #[serde(default)]
    relay_signing_secret_env: Option<String>,
    #[serde(default)]
    relay_token_ttl_secs: Option<u64>,
    #[serde(default)]
    slack_webhook_url_env: Option<String>,
    #[serde(default)]
    telegram_bot_token_env: Option<String>,
    #[serde(default)]
    telegram_chat_id: Option<String>,
    #[serde(default)]
    notify_on_mission_budget_paused: Option<bool>,
    #[serde(default)]
    notify_on_mission_completed: Option<bool>,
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
    budgets_enabled: Option<bool>,
    #[serde(default)]
    max_event_hops: Option<u8>,
    #[serde(default)]
    default_max_steps: Option<usize>,
    #[serde(default)]
    approval_timeout_secs: Option<u64>,
    #[serde(default)]
    max_concurrent_runs: Option<usize>,
    #[serde(default)]
    max_concurrent_workers_per_mission: Option<u32>,
    #[serde(default)]
    idempotency_ttl_secs: Option<u64>,
    #[serde(default)]
    default_mission_budget: Option<MissionBudget>,
    #[serde(default)]
    budget_presets: Option<BTreeMap<String, MissionBudget>>,
}

#[derive(Debug, Default, Deserialize)]
struct AutonomyPatch {
    #[serde(default)]
    default_tier: Option<AutonomyTier>,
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
    #[serde(default)]
    vision: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct CopilotPatch {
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
pub(super) struct UpdateSettingsRequest {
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
    #[serde(default)]
    autonomy: Option<AutonomyPatch>,
}

fn sanitize_budget(mut budget: MissionBudget, default_profile: Option<&str>) -> MissionBudget {
    if budget
        .profile
        .as_deref()
        .map(str::trim)
        .is_none_or(str::is_empty)
    {
        budget.profile = default_profile.map(str::to_string);
    }
    if budget.warn_threshold_pct == 0 {
        budget.warn_threshold_pct = 80;
    } else {
        budget.warn_threshold_pct = budget.warn_threshold_pct.clamp(1, 99);
    }
    budget
}

fn build_settings_response(rt: &AgentRuntime) -> SettingsResponse {
    let notifications = rt.notifications_config();
    let scheduler = rt.scheduler_config();
    let memory = rt.memory_config();
    let guardrails = rt.guardrails_config();
    let autonomy = rt.autonomy_config();
    let redact = rt.redact_secrets_enabled();
    let copilot_cfg = rt.copilot_config();
    let cached_native_auth = rt.cached_copilot_auth();
    let github_token_configured = CopilotSidecarProvider::has_real_github_token_in(&rt.secrets);

    let mut providers_env_status = Vec::new();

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
                vision: b.vision,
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
            relay_signing_secret_env: notifications.relay_signing_secret_env.clone(),
            relay_signing_secret_configured: rt
                .secrets
                .is_configured(&notifications.relay_signing_secret_env),
            slack_webhook_env: notifications.slack_webhook_url_env.clone(),
            slack_webhook_configured: rt
                .secrets
                .is_configured(&notifications.slack_webhook_url_env),
            telegram_bot_token_env: notifications.telegram_bot_token_env.clone(),
            telegram_bot_token_configured: rt
                .secrets
                .is_configured(&notifications.telegram_bot_token_env),
        },
        notifications,
        scheduler,
        memory,
        guardrails,
        autonomy,
        providers_env_status,
    }
}

pub(super) async fn get_settings(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    Json(build_settings_response(&rt))
}

pub(super) async fn check_copilot_auth_status(
    State(rt): State<Arc<AgentRuntime>>,
) -> impl IntoResponse {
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

pub(super) async fn update_settings(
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
        rt.bus
            .update_guardrails(rt.guardrails_config().max_event_hops, redact);
    }

    if let Some(patch) = req.notifications {
        let mut next_notif = rt.notifications_config();
        if let Some(v) = patch.enabled {
            next_notif.enabled = v;
        }
        if let Some(v) = patch.notify_on_approval {
            next_notif.notify_on_approval = v;
        }
        if let Some(v) = patch.notify_on_clarification {
            next_notif.notify_on_clarification = v;
        }
        if let Some(v) = patch.notify_on_auth_required {
            next_notif.notify_on_auth_required = v;
        }
        if let Some(v) = patch.notify_on_failure {
            next_notif.notify_on_failure = v;
        }
        if let Some(v) = patch.ui_base_url {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                next_notif.ui_base_url = trimmed.to_string();
            }
        }
        if patch.clear_quiet_hours == Some(true) {
            next_notif.quiet_hours_start = None;
            next_notif.quiet_hours_end = None;
        } else {
            if let Some(h) = patch.quiet_hours_start {
                next_notif.quiet_hours_start = Some(h.min(23));
            }
            if let Some(h) = patch.quiet_hours_end {
                next_notif.quiet_hours_end = Some(h.min(23));
            }
        }
        if let Some(v) = patch.weekdays_only {
            next_notif.weekdays_only = v;
        }
        if let Some(v) = patch.dedup_window_secs {
            next_notif.dedup_window_secs = v.min(86_400);
        }
        if let Some(v) = patch.relay_enabled {
            next_notif.relay_enabled = v;
        }
        if let Some(v) = patch.public_callback_base_url {
            let trimmed = v.trim().trim_end_matches('/').to_string();
            if !trimmed.is_empty()
                && !trimmed.starts_with("https://")
                && !trimmed.starts_with("http://")
            {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": "public_callback_base_url must start with https:// or http://"
                    })),
                )
                    .into_response();
            }
            next_notif.public_callback_base_url = trimmed;
        }
        if let Some(v) = patch.relay_signing_secret_env {
            let trimmed = v.trim();
            next_notif.relay_signing_secret_env = if trimmed.is_empty() {
                default_relay_signing_secret_env()
            } else {
                match validate_secret_name(trimmed) {
                    Ok(valid) => valid,
                    Err(err) => {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": format!("invalid relay_signing_secret_env: {err}") })),
                        )
                            .into_response();
                    }
                }
            };
            rt.secrets
                .register_secret_key_name(&next_notif.relay_signing_secret_env);
        }
        if let Some(v) = patch.relay_token_ttl_secs {
            next_notif.relay_token_ttl_secs = v.clamp(60, 86_400);
        }
        if let Some(v) = patch.slack_webhook_url_env {
            let trimmed = v.trim();
            next_notif.slack_webhook_url_env = if trimmed.is_empty() {
                default_slack_webhook_env()
            } else {
                match validate_secret_name(trimmed) {
                    Ok(valid) => valid,
                    Err(err) => {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": format!("invalid slack_webhook_url_env: {err}") })),
                        )
                            .into_response();
                    }
                }
            };
            rt.secrets
                .register_secret_key_name(&next_notif.slack_webhook_url_env);
        }
        if let Some(v) = patch.telegram_bot_token_env {
            let trimmed = v.trim();
            next_notif.telegram_bot_token_env = if trimmed.is_empty() {
                default_telegram_bot_token_env()
            } else {
                match validate_secret_name(trimmed) {
                    Ok(valid) => valid,
                    Err(err) => {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": format!("invalid telegram_bot_token_env: {err}") })),
                        )
                            .into_response();
                    }
                }
            };
            rt.secrets
                .register_secret_key_name(&next_notif.telegram_bot_token_env);
        }
        if let Some(v) = patch.telegram_chat_id {
            next_notif.telegram_chat_id = v.trim().to_string();
        }
        if let Some(v) = patch.notify_on_mission_budget_paused {
            next_notif.notify_on_mission_budget_paused = v;
        }
        if let Some(v) = patch.notify_on_mission_completed {
            next_notif.notify_on_mission_completed = v;
        }

        if let Ok(mut guard) = rt.live_notifications.write() {
            *guard = next_notif;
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
        let mut next = rt.guardrails_config();
        if let Some(v) = patch.budgets_enabled {
            next.budgets_enabled = v;
        }
        if let Some(v) = patch.max_event_hops {
            next.max_event_hops = v.clamp(1, 16);
        }
        if let Some(v) = patch.default_max_steps {
            next.default_max_steps = v.clamp(1, 100);
        }
        if let Some(v) = patch.approval_timeout_secs {
            next.approval_timeout_secs = v.clamp(60, 604_800);
        }
        if let Some(v) = patch.max_concurrent_runs {
            next.max_concurrent_runs = v.clamp(1, 64);
        }
        if let Some(v) = patch.max_concurrent_workers_per_mission {
            next.max_concurrent_workers_per_mission = v.clamp(1, 16);
        }
        if let Some(v) = patch.idempotency_ttl_secs {
            next.idempotency_ttl_secs = v.clamp(60, 2_592_000);
        }
        if let Some(budget) = patch.default_mission_budget {
            next.default_mission_budget = sanitize_budget(budget, Some("standard"));
        }
        if let Some(presets) = patch.budget_presets {
            for (raw_key, budget) in presets {
                let key = raw_key.trim().to_ascii_lowercase();
                if key.is_empty() {
                    continue;
                }
                let cleaned = sanitize_budget(budget, Some(&key));
                next.budget_presets.insert(key, cleaned);
            }
        }
        let max_event_hops = next.max_event_hops;
        // Applies live to both `live_guardrails` AND `rt.concurrency.set_limit(...)`.
        rt.update_live_guardrails(next);
        rt.bus
            .update_guardrails(max_event_hops, rt.redact_secrets_enabled());
    }

    if let Some(patch) = req.autonomy {
        if let Some(tier) = patch.default_tier {
            if let Ok(mut guard) = rt.live_autonomy.write() {
                guard.default_tier = tier;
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
                vision: true,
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
            if let Some(vision) = byok_patch.vision {
                byok.vision = vision;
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

// ---------------------------------------------------------------------------
// Phase 3 Standing Rules CRUD (`/api/rules`)
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
pub(super) struct RulesQuery {
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(default)]
    active_only: bool,
}

pub(super) async fn list_rules(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<RulesQuery>,
) -> impl IntoResponse {
    match rt
        .db
        .list_standing_rules(q.agent_id.as_deref(), q.active_only)
    {
        Ok(rules) => (StatusCode::OK, Json(json!(rules))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn create_rule(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<CreateStandingRuleRequest>,
) -> impl IntoResponse {
    match rt.db.create_standing_rule(&req) {
        Ok(rule) => (StatusCode::CREATED, Json(json!(rule))).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn update_rule(
    State(rt): State<Arc<AgentRuntime>>,
    Path(rule_id): Path<String>,
    Json(req): Json<UpdateStandingRuleRequest>,
) -> impl IntoResponse {
    match rt.db.update_standing_rule(&rule_id, &req) {
        Ok(Some(rule)) => (StatusCode::OK, Json(json!(rule))).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("standing rule `{rule_id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn delete_rule(
    State(rt): State<Arc<AgentRuntime>>,
    Path(rule_id): Path<String>,
) -> impl IntoResponse {
    match rt.db.delete_standing_rule(&rule_id) {
        Ok(true) => (
            StatusCode::OK,
            Json(json!({ "deleted": true, "id": rule_id })),
        )
            .into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "deleted": false,
                "id": rule_id,
                "error": format!("standing rule `{rule_id}` not found"),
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

// ---------------------------------------------------------------------------
// MCP Server Management & Live Connection Probing (Preserved 1:1)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(super) struct ToggleMcpRequest {
    enabled: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct UpsertMcpServerRequest {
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

#[derive(Debug, Deserialize)]
pub(super) struct SaveMcpConfigRequest {
    raw: String,
}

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

pub(super) async fn list_integrations(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    let items: Vec<_> = rt
        .mcp_store
        .list()
        .iter()
        .map(|srv| rt.mcp_store.server_to_api_json(srv))
        .collect();
    Json(items)
}

pub(super) async fn get_mcp_config(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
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

pub(super) async fn save_mcp_config(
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

pub(super) async fn create_mcp_integration(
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

pub(super) async fn update_mcp_integration(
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

pub(super) async fn toggle_mcp_integration(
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

pub(super) async fn delete_mcp_integration(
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

pub(super) async fn check_mcp_integration(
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
// Encrypted Secrets Vault API (Write-Only: NEVER returns plaintext values)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(super) struct UpsertSecretRequest {
    value: String,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ImportDotenvRequest {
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

    let notifications = rt.notifications_config();
    if !notifications.teams_webhook_url_env.trim().is_empty() {
        push_slot(
            &notifications.teams_webhook_url_env,
            "notification",
            "Microsoft Teams incoming webhook URL",
            "notifications.teams".to_string(),
        );
    }
    if !notifications.slack_webhook_url_env.trim().is_empty() {
        push_slot(
            &notifications.slack_webhook_url_env,
            "notification",
            "Slack incoming webhook URL for approval & mission alerts",
            "notifications.slack".to_string(),
        );
    }
    if !notifications.telegram_bot_token_env.trim().is_empty() {
        push_slot(
            &notifications.telegram_bot_token_env,
            "notification",
            "Telegram Bot API token for interactive approval relays",
            "notifications.telegram".to_string(),
        );
    }
    if !notifications.relay_signing_secret_env.trim().is_empty() {
        push_slot(
            &notifications.relay_signing_secret_env,
            "security",
            "HMAC-SHA256 signing secret for remote approval relay callbacks & Telegram webhooks",
            "notifications.relay".to_string(),
        );
    }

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

pub(super) async fn list_secrets(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    let slots = collect_known_secret_slots(&rt);
    Json(rt.secrets.status_response(slots))
}

pub(super) async fn upsert_secret(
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

pub(super) async fn delete_secret(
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

pub(super) async fn import_dotenv_secrets(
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
