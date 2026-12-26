use super::briefing::{build_mission_voice_briefing, clip_spoken_label};
use super::types::{
    resolve_realtime_gemini_secret, resolve_realtime_openai_secret, sanitize_error_text,
    RealtimeSessionRequest, RealtimeSessionResponse, RealtimeVoiceToolCallRequest,
    RealtimeVoiceToolCallResponse, ALLOWED_REALTIME_VOICE_TOOLS, DEFAULT_GEMINI_LIVE_MODEL,
    DEFAULT_GEMINI_LIVE_VOICE, DEFAULT_OPENAI_REALTIME_MODEL, DEFAULT_OPENAI_REALTIME_VOICE,
    REALTIME_SESSION_TIMEOUT_SECS, SUPPORTED_GEMINI_LIVE_VOICES, SUPPORTED_OPENAI_REALTIME_VOICES,
};
use crate::db::missions::MissionListFilter;
use crate::missions::MissionService;
use crate::policy::PolicyEvalContext;
use crate::state::AgentRuntime;
use crate::workforce::resolve_for_agent;
use anyhow::{anyhow, Context, Result};
use axum::extract::State;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use jarvis_core::config::VoiceConfig;
use jarvis_core::{
    AgentDefinition, AgentFrontmatter, AgentPermissions, ApprovalDecisionRequest, AutonomyTier,
    CancelMissionRequest, ContextRequest, ContextZone, CreateMissionRequest, InjectionProfile,
    MemoryCategory, MemoryVisibility, MissionBudget, MissionMode, MissionSource, MissionStatus,
    ResumeMissionRequest, TriggerSpec,
};
use reqwest::Client;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tracing::warn;

/// Minimal fallback instructions used ONLY when no `jarvis` agent definition is loaded
/// or its frontmatter does not declare a structured `personality` / `voice` profile.
const FALLBACK_REALTIME_VOICE_INSTRUCTIONS: &str = "\
You are Jarvis, operating over a live full-duplex voice link. \
Keep spoken replies concise (1 to 3 sentences) and avoid reading raw JSON, UUIDs, or markdown syntax aloud. \
Always inspect live mission or approval state with your scoped tools before quoting statuses, and only call decide_approval after explicit spoken confirmation.";

/// Composes base realtime voice instructions from the loaded agent's structured
/// `personality` and `voice` frontmatter profiles, falling back to a minimal default
/// only when no agent or structured profile is present.
pub fn resolve_base_realtime_voice_instructions(agent: Option<&AgentDefinition>) -> String {
    agent
        .and_then(AgentDefinition::build_realtime_voice_instructions)
        .unwrap_or_else(|| FALLBACK_REALTIME_VOICE_INSTRUCTIONS.to_string())
}

fn sanitize_realtime_model(raw: Option<&str>, default_model: &str) -> String {
    let Some(candidate) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return default_model.to_string();
    };
    let clean: String = candidate
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '/'))
        .take(96)
        .collect();
    if clean.is_empty() {
        default_model.to_string()
    } else {
        clean
    }
}

pub(super) fn sanitize_openai_realtime_voice(raw: Option<&str>) -> String {
    if let Some(candidate) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        for allowed in SUPPORTED_OPENAI_REALTIME_VOICES {
            if allowed.eq_ignore_ascii_case(candidate) {
                return (*allowed).to_string();
            }
        }
    }
    DEFAULT_OPENAI_REALTIME_VOICE.to_string()
}

pub(super) fn sanitize_gemini_live_voice(raw: Option<&str>) -> String {
    if let Some(candidate) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        for allowed in SUPPORTED_GEMINI_LIVE_VOICES {
            if allowed.eq_ignore_ascii_case(candidate) {
                return (*allowed).to_string();
            }
        }
    }
    DEFAULT_GEMINI_LIVE_VOICE.to_string()
}

fn normalize_openai_v1_root(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return "https://api.openai.com/v1".to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    for suffix in [
        "/audio/transcriptions",
        "/audio/speech",
        "/realtime/sessions",
        "/realtime",
    ] {
        if lower.ends_with(suffix) {
            return trimmed[..trimmed.len() - suffix.len()]
                .trim_end_matches('/')
                .to_string();
        }
    }
    trimmed.to_string()
}

pub fn build_openai_realtime_sessions_url(base_url: &str) -> String {
    let root = normalize_openai_v1_root(base_url);
    format!("{root}/realtime/sessions")
}

pub fn build_openai_realtime_webrtc_url(base_url: &str, model: &str) -> String {
    let root = normalize_openai_v1_root(base_url);
    let safe_model = sanitize_realtime_model(Some(model), DEFAULT_OPENAI_REALTIME_MODEL);
    format!("{root}/realtime?model={safe_model}")
}

pub fn build_gemini_live_ws_url(base_url: &str) -> String {
    const DEFAULT_HOST: &str = "wss://generativelanguage.googleapis.com";
    const WS_PATH: &str =
        "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";

    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return format!("{DEFAULT_HOST}{WS_PATH}");
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("wss://") || lower.starts_with("ws://") {
        if lower.contains("bidigeneratecontent") {
            return trimmed.to_string();
        }
        let authority_end = trimmed[trimmed.find("://").unwrap_or(0) + 3..]
            .find('/')
            .map(|rel| trimmed.find("://").unwrap_or(0) + 3 + rel)
            .unwrap_or(trimmed.len());
        return format!("{}{WS_PATH}", &trimmed[..authority_end]);
    }
    let ws_prefixed = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        return format!("{DEFAULT_HOST}{WS_PATH}");
    };
    let scheme_end = ws_prefixed.find("://").unwrap_or(0) + 3;
    let authority_end = ws_prefixed[scheme_end..]
        .find('/')
        .map(|rel| scheme_end + rel)
        .unwrap_or(ws_prefixed.len());
    format!("{}{WS_PATH}", &ws_prefixed[..authority_end])
}

/// Builds the exact OpenAI Realtime function tool schemas for the 7 allowlisted Mission-Bridge tools.
pub fn build_realtime_voice_tools_openai() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "name": "mission_briefing",
            "description": "Get a concise spoken briefing of active missions, paused missions, and pending approvals.",
            "parameters": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
        json!({
            "type": "function",
            "name": "create_mission",
            "description": "Create and optionally start a tracked Jarvis mission for a goal.",
            "parameters": {
                "type": "object",
                "properties": {
                    "goal": {
                        "type": "string",
                        "description": "Clear description of what the mission should accomplish."
                    },
                    "title": {
                        "type": "string",
                        "description": "Optional short title for the mission."
                    },
                    "mode": {
                        "type": "string",
                        "enum": ["single", "swarm"],
                        "description": "Execution mode: single agent or coordinated swarm."
                    },
                    "owner_agent_id": {
                        "type": "string",
                        "description": "Optional owner agent ID (defaults to jarvis)."
                    },
                    "priority": {
                        "type": "string",
                        "enum": ["low", "normal", "high", "urgent"],
                        "description": "Optional mission priority."
                    },
                    "auto_start": {
                        "type": "boolean",
                        "description": "Whether to start the mission immediately (default true)."
                    }
                },
                "required": ["goal"],
                "additionalProperties": false
            }
        }),
        json!({
            "type": "function",
            "name": "list_missions",
            "description": "List Jarvis missions with optional status filter.",
            "parameters": {
                "type": "object",
                "properties": {
                    "status": {
                        "type": "string",
                        "description": "Optional status filter: running, queued, waiting_approval, paused_budget, interrupted, completed, failed, canceled, or all."
                    },
                    "include_terminal": {
                        "type": "boolean",
                        "description": "Include completed, failed, and canceled missions (default false)."
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum number of missions to return (1-50, default 15)."
                    }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "type": "function",
            "name": "resume_mission",
            "description": "Resume an interrupted, paused, or queued mission by its ID.",
            "parameters": {
                "type": "object",
                "properties": {
                    "mission_id": {
                        "type": "string",
                        "description": "ID of the mission to resume."
                    },
                    "instruction": {
                        "type": "string",
                        "description": "Optional follow-up instruction for the resumed mission."
                    },
                    "retry_interrupted_steps": {
                        "type": "boolean",
                        "description": "Whether to retry interrupted steps (default true)."
                    }
                },
                "required": ["mission_id"],
                "additionalProperties": false
            }
        }),
        json!({
            "type": "function",
            "name": "cancel_mission",
            "description": "Cancel or stop an active or paused mission by its ID.",
            "parameters": {
                "type": "object",
                "properties": {
                    "mission_id": {
                        "type": "string",
                        "description": "ID of the mission to cancel."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Optional reason for canceling the mission."
                    }
                },
                "required": ["mission_id"],
                "additionalProperties": false
            }
        }),
        json!({
            "type": "function",
            "name": "list_pending_approvals",
            "description": "List all pending tool approval requests waiting for user confirmation.",
            "parameters": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
        json!({
            "type": "function",
            "name": "decide_approval",
            "description": "Approve or reject a pending tool approval request after explicit spoken confirmation from the user.",
            "parameters": {
                "type": "object",
                "properties": {
                    "approval_id": {
                        "type": "string",
                        "description": "ID of the pending approval request."
                    },
                    "approved": {
                        "type": "boolean",
                        "description": "true to approve the action, false to reject it."
                    },
                    "note": {
                        "type": "string",
                        "description": "Optional short note recorded with the decision."
                    },
                    "scope": {
                        "type": "string",
                        "enum": ["once", "session"],
                        "description": "Approval scope (default once)."
                    }
                },
                "required": ["approval_id", "approved"],
                "additionalProperties": false
            }
        }),
    ]
}

fn strip_additional_properties(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("additionalProperties");
            for v in map.values_mut() {
                strip_additional_properties(v);
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_additional_properties(item);
            }
        }
        _ => {}
    }
}

/// Builds Gemini Live `functionDeclarations` entries for the 7 allowlisted Mission-Bridge tools.
pub fn build_realtime_voice_tools_gemini() -> Vec<Value> {
    build_realtime_voice_tools_openai()
        .into_iter()
        .map(|tool| {
            let name = tool
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let description = tool
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let mut parameters = tool
                .get("parameters")
                .cloned()
                .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
            strip_additional_properties(&mut parameters);
            json!({
                "name": name,
                "description": description,
                "parameters": parameters,
            })
        })
        .collect()
}

fn realtime_unavailable_response(
    status: StatusCode,
    message: impl Into<String>,
) -> axum::response::Response {
    (
        status,
        Json(json!({
            "error": message.into(),
            "fallback": "turn_based",
            "supported_providers": ["openai", "gemini"],
        })),
    )
        .into_response()
}

pub(super) async fn build_realtime_voice_instructions(rt: &AgentRuntime) -> String {
    let jarvis_agent = rt.get_agent("jarvis").ok();
    let base_instructions = resolve_base_realtime_voice_instructions(jarvis_agent.as_ref());

    let continuity_cfg = rt.continuity_config();
    if !continuity_cfg.enabled {
        return base_instructions;
    }

    let workdir = rt.current_default_working_directory();
    let scope = jarvis_core::infer_scope_from_context(Some(&workdir), &json!({}));
    let zone = jarvis_core::infer_zone_from_context(
        Some(&workdir),
        Some(&scope),
        &continuity_cfg.default_zone,
    );
    let mut allowed_scopes = vec!["global".to_string(), "workspace".to_string()];
    if !scope.is_empty() && !allowed_scopes.contains(&scope) {
        allowed_scopes.push(scope);
    }

    let req = ContextRequest {
        agent_id: "jarvis".to_string(),
        thread_id: None,
        run_id: None,
        mission_id: None,
        user_prompt: "Live executive voice call starting. Surface current focus, open loops, and upcoming deadlines.".to_string(),
        working_directory: Some(workdir),
        zone,
        allowed_zones: vec![
            ContextZone::Global,
            ContextZone::Enterprise,
            ContextZone::Personal,
        ],
        allowed_scopes,
        allowed_categories: vec![
            MemoryCategory::Identity,
            MemoryCategory::Goal,
            MemoryCategory::Episodic,
            MemoryCategory::Semantic,
            MemoryCategory::Procedural,
        ],
        allowed_visibilities: vec![
            MemoryVisibility::Orchestrator,
            MemoryVisibility::Workforce,
        ],
        profile: InjectionProfile::SpokenExecutive,
        budget_tokens: Some(continuity_cfg.voice_budget_tokens),
        since_ts: None,
        dry_run: false,
    };

    match rt.continuity.prepare_injection(&req).await {
        Ok(rendered) if !rendered.prompt_block.trim().is_empty() => format!(
            "{}\n\n{}",
            base_instructions,
            rendered.prompt_block.trim()
        ),
        Ok(_) => base_instructions,
        Err(err) => {
            warn!(%err, "Failed to prepare SpokenExecutive continuity context for voice session");
            base_instructions
        }
    }
}

async fn mint_openai_realtime_session(
    voice_cfg: &VoiceConfig,
    api_key: &str,
    model: &str,
    voice: &str,
    instructions: String,
) -> Result<RealtimeSessionResponse> {
    let sessions_url = build_openai_realtime_sessions_url(&voice_cfg.openai_base_url);
    let endpoint_url = build_openai_realtime_webrtc_url(&voice_cfg.openai_base_url, model);
    let tools = build_realtime_voice_tools_openai();

    let payload = json!({
        "model": model,
        "voice": voice,
        "instructions": instructions,
        "tools": tools,
        "tool_choice": "auto",
        "modalities": ["audio", "text"],
        "input_audio_transcription": {
            "model": "whisper-1"
        },
        "turn_detection": {
            "type": "server_vad",
            "create_response": true,
            "interrupt_response": true
        }
    });

    let client = Client::builder()
        .timeout(Duration::from_secs(REALTIME_SESSION_TIMEOUT_SECS))
        .build()
        .context("failed to build HTTP client for OpenAI Realtime session")?;

    let resp = client
        .post(&sessions_url)
        .header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", api_key.trim()),
        )
        .json(&payload)
        .send()
        .await
        .map_err(|err| {
            anyhow!(
                "OpenAI Realtime session request failed: {}",
                sanitize_error_text(&err.to_string())
            )
        })?;

    let status = resp.status();
    let raw_text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(anyhow!(
            "OpenAI Realtime session API error ({status}): {}",
            sanitize_error_text(&raw_text)
        ));
    }

    let parsed: Value = serde_json::from_str(&raw_text)
        .context("failed to parse OpenAI Realtime session JSON response")?;

    let client_secret = parsed
        .pointer("/client_secret/value")
        .and_then(|v| v.as_str())
        .or_else(|| parsed.get("client_secret").and_then(|v| v.as_str()))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("OpenAI Realtime session response did not include client_secret"))?
        .to_string();

    let expires_at = parsed
        .pointer("/client_secret/expires_at")
        .and_then(|v| v.as_i64())
        .or_else(|| parsed.get("expires_at").and_then(|v| v.as_i64()));

    Ok(RealtimeSessionResponse {
        provider: "openai".to_string(),
        transport: "webrtc".to_string(),
        model: model.to_string(),
        voice: voice.to_string(),
        client_secret: Some(client_secret),
        expires_at,
        endpoint_url: Some(endpoint_url),
        ws_url: None,
        api_key_ephemeral_token_or_ws_auth: None,
        instructions,
        tools,
    })
}

fn build_gemini_live_session(
    voice_cfg: &VoiceConfig,
    api_key: &str,
    model: &str,
    voice: &str,
    instructions: String,
) -> RealtimeSessionResponse {
    let ws_url = build_gemini_live_ws_url(&voice_cfg.gemini_base_url);
    let tools = build_realtime_voice_tools_gemini();
    RealtimeSessionResponse {
        provider: "gemini".to_string(),
        transport: "websocket".to_string(),
        model: model.to_string(),
        voice: voice.to_string(),
        client_secret: None,
        expires_at: None,
        endpoint_url: None,
        ws_url: Some(ws_url),
        api_key_ephemeral_token_or_ws_auth: Some(api_key.trim().to_string()),
        instructions,
        tools,
    }
}

pub(super) async fn create_realtime_session(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<RealtimeSessionRequest>,
) -> impl IntoResponse {
    let voice_cfg = rt.voice_config();
    let requested = req
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("auto")
        .to_ascii_lowercase();

    let openai_secret = resolve_realtime_openai_secret(&rt, &voice_cfg);
    let gemini_secret = resolve_realtime_gemini_secret(&rt, &voice_cfg);

    let chosen: (&'static str, String) = match requested.as_str() {
        "openai" => match openai_secret {
            Some((_, key)) => ("openai", key),
            None => {
                return realtime_unavailable_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "OpenAI Realtime Voice is not configured (checked VOICE_OPENAI_API_KEY and JARVIS_OPENAI_API_KEY). Configure an OpenAI key in Settings -> Voice or Settings -> Secrets, or use Turn-Based Voice.",
                );
            }
        },
        "gemini" => match gemini_secret {
            Some((_, key)) => ("gemini", key),
            None => {
                return realtime_unavailable_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Gemini Live Voice is not configured (checked VOICE_GEMINI_API_KEY and GEMINI_API_KEY). Configure a Gemini key in Settings -> Voice or Settings -> Secrets, or use Turn-Based Voice.",
                );
            }
        },
        "auto" => {
            let prefer_gemini = voice_cfg.stt_provider.trim().eq_ignore_ascii_case("gemini");
            if prefer_gemini {
                if let Some((_, key)) = gemini_secret {
                    ("gemini", key)
                } else if let Some((_, key)) = openai_secret {
                    ("openai", key)
                } else {
                    return realtime_unavailable_response(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "No live realtime voice provider is configured (checked VOICE_OPENAI_API_KEY / JARVIS_OPENAI_API_KEY and VOICE_GEMINI_API_KEY / GEMINI_API_KEY). Falling back to Turn-Based Voice.",
                    );
                }
            } else if let Some((_, key)) = openai_secret {
                ("openai", key)
            } else if let Some((_, key)) = gemini_secret {
                ("gemini", key)
            } else {
                return realtime_unavailable_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "No live realtime voice provider is configured (checked VOICE_OPENAI_API_KEY / JARVIS_OPENAI_API_KEY and VOICE_GEMINI_API_KEY / GEMINI_API_KEY). Falling back to Turn-Based Voice.",
                );
            }
        }
        other => {
            return realtime_unavailable_response(
                StatusCode::BAD_REQUEST,
                format!(
                    "Unsupported realtime voice provider `{other}` (expected auto, openai, or gemini)"
                ),
            );
        }
    };

    let mut headers = axum::http::HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));

    let instructions = build_realtime_voice_instructions(&rt).await;
    let jarvis_preferred_voice = rt
        .get_agent("jarvis")
        .ok()
        .and_then(|agent| agent.preferred_voice().map(str::to_string));
    let requested_voice = req
        .voice
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(jarvis_preferred_voice.as_deref());

    match chosen {
        ("openai", api_key) => {
            let model = sanitize_realtime_model(req.model.as_deref(), DEFAULT_OPENAI_REALTIME_MODEL);
            let voice = sanitize_openai_realtime_voice(requested_voice);
            match mint_openai_realtime_session(&voice_cfg, &api_key, &model, &voice, instructions)
                .await
            {
                Ok(session) => (StatusCode::OK, headers, Json(session)).into_response(),
                Err(err) => {
                    let safe = sanitize_error_text(&err.to_string());
                    warn!(provider = "openai", error = %safe, "Failed to mint OpenAI Realtime session");
                    realtime_unavailable_response(StatusCode::BAD_GATEWAY, safe)
                }
            }
        }
        ("gemini", api_key) => {
            let model = sanitize_realtime_model(req.model.as_deref(), DEFAULT_GEMINI_LIVE_MODEL);
            let voice = sanitize_gemini_live_voice(requested_voice);
            let session =
                build_gemini_live_session(&voice_cfg, &api_key, &model, &voice, instructions);
            (StatusCode::OK, headers, Json(session)).into_response()
        }
        _ => realtime_unavailable_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "No live realtime voice provider is configured.",
        ),
    }
}

// ---------------------------------------------------------------------------
// Thin Realtime Voice Bridge (`POST /api/voice/realtime/tool-call`)
// ---------------------------------------------------------------------------

fn build_voice_bridge_policy_spec(
    rt: &AgentRuntime,
    owner_agent_id: &str,
) -> (crate::workforce::EffectiveCapabilitySpec, PolicyEvalContext) {
    let guardrails = rt.guardrails_config();
    let default_tier = rt.autonomy_config().default_tier;
    let workdir = PathBuf::from(rt.current_default_working_directory());
    let agent = rt.get_agent(owner_agent_id).unwrap_or_else(|_| AgentDefinition {
        meta: AgentFrontmatter {
            id: owner_agent_id.to_string(),
            name: owner_agent_id.to_string(),
            version: "1.0.0".to_string(),
            description: "Voice realtime bridge scope".to_string(),
            enabled: true,
            provider: None,
            model: None,
            working_directory: None,
            permission_mode: None,
            agent_mode: None,
            fresh_thread_per_run: None,
            max_steps: guardrails.default_max_steps,
            triggers: vec![TriggerSpec::Manual],
            mcp_servers: Vec::new(),
            tools: Vec::new(),
            permissions: AgentPermissions::default(),
            archived: false,
            archived_at: None,
            archetype: None,
            autonomy_tier: Some(default_tier),
            default_budget: None,
            memory_scope: None,
            tags: Vec::new(),
            draft: false,
            last_dry_run_at: None,
            last_dry_run_passed: None,
            personality: None,
            voice: None,
        },
        instructions: String::new(),
        source_path: PathBuf::from("voice-realtime-bridge"),
    });

    let spec = resolve_for_agent(
        &agent,
        None,
        None,
        &[],
        &rt.default_enabled_mcp_names(),
        workdir,
        &guardrails.default_mission_budget,
        rt.memory_config().proactive_wiki_recall,
        false,
    );
    let eval_ctx = PolicyEvalContext {
        thread_id: "voice-realtime-bridge".to_string(),
        run_id: "voice-realtime-bridge".to_string(),
        mission_id: None,
        default_mission_budget: guardrails.default_mission_budget,
        budgets_enabled: guardrails.budgets_enabled,
    };
    (spec, eval_ctx)
}

fn opt_arg_str<'a>(args: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for key in keys {
        if let Some(s) = args.get(*key).and_then(|v| v.as_str()) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }
    None
}

pub(super) async fn realtime_tool_call(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<RealtimeVoiceToolCallRequest>,
) -> impl IntoResponse {
    let tool = req.tool.trim().to_ascii_lowercase();
    if !ALLOWED_REALTIME_VOICE_TOOLS.contains(&tool.as_str()) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "tool": req.tool,
                "error": format!(
                    "Tool `{}` is not permitted on the realtime voice bridge. Only scoped Mission and Gate control tools are allowed.",
                    req.tool
                ),
                "allowed_tools": ALLOWED_REALTIME_VOICE_TOOLS,
            })),
        )
            .into_response();
    }

    let args = if req.arguments.is_object() {
        req.arguments
    } else {
        json!({})
    };

    match tool.as_str() {
        "mission_briefing" => match build_mission_voice_briefing(&rt) {
            Ok(briefing) => {
                let spoken = briefing.spoken_summary.clone();
                (
                    StatusCode::OK,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: true,
                        tool,
                        spoken_summary: Some(spoken),
                        result: Some(json!(briefing)),
                        error: None,
                    }),
                )
                    .into_response()
            }
            Err(err) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(RealtimeVoiceToolCallResponse {
                    ok: false,
                    tool,
                    spoken_summary: None,
                    result: None,
                    error: Some(sanitize_error_text(&err.to_string())),
                }),
            )
                .into_response(),
        },

        "list_missions" => {
            let status_filter = opt_arg_str(&args, &["status"]).and_then(|raw| {
                let lower = raw.to_ascii_lowercase();
                if lower == "all" {
                    None
                } else {
                    Some(MissionStatus::from_db(&lower))
                }
            });
            let include_terminal = args
                .get("include_terminal")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
                || status_filter.is_some_and(|s| s.is_terminal());
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .map(|n| (n as usize).clamp(1, 50))
                .unwrap_or(15);

            let svc = MissionService::new(Arc::clone(&rt));
            match svc.list_missions(&MissionListFilter {
                status: status_filter,
                include_terminal,
                limit: Some(limit),
                ..Default::default()
            }) {
                Ok(missions) => {
                    let spoken = if missions.is_empty() {
                        "No matching missions found.".to_string()
                    } else if missions.len() == 1 {
                        format!(
                            "Found 1 mission: {} ({}).",
                            clip_spoken_label(&missions[0].title, 56),
                            missions[0].status.as_str().replace('_', " ")
                        )
                    } else {
                        let names: Vec<String> = missions
                            .iter()
                            .take(3)
                            .map(|m| clip_spoken_label(&m.title, 48))
                            .collect();
                        format!("Found {} missions: {}.", missions.len(), names.join(", "))
                    };
                    (
                        StatusCode::OK,
                        Json(RealtimeVoiceToolCallResponse {
                            ok: true,
                            tool,
                            spoken_summary: Some(spoken),
                            result: Some(json!({ "missions": missions })),
                            error: None,
                        }),
                    )
                        .into_response()
                }
                Err(err) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: None,
                        result: None,
                        error: Some(sanitize_error_text(&err.to_string())),
                    }),
                )
                    .into_response(),
            }
        }

        "create_mission" => {
            let Some(goal) = opt_arg_str(&args, &["goal", "prompt", "description"]) else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: None,
                        result: None,
                        error: Some("`goal` is required to create a mission".to_string()),
                    }),
                )
                    .into_response();
            };

            let owner_agent_id = opt_arg_str(&args, &["owner_agent_id", "agent_id"])
                .unwrap_or("jarvis")
                .to_string();

            // Enforce PolicyEngine anti-self-escalation invariants on realtime voice models.
            let (spec, eval_ctx) = build_voice_bridge_policy_spec(&rt, &owner_agent_id);
            if let Some((reason, _risk, _cat)) = rt.policy.evaluate_control_plane_gate(
                &spec,
                &eval_ctx,
                "jarvis_mission_create",
                &args,
            ) {
                return (
                    StatusCode::FORBIDDEN,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: Some(
                            "That mission requests elevated permissions or budget and needs confirmation in the Jarvis UI.".to_string(),
                        ),
                        result: None,
                        error: Some(format!("Blocked by PolicyEngine: {reason}")),
                    }),
                )
                    .into_response();
            }

            let mode = opt_arg_str(&args, &["mode"])
                .map(MissionMode::from_db)
                .unwrap_or(MissionMode::Single);
            let budget = args
                .get("budget")
                .filter(|v| !v.is_null())
                .and_then(|v| serde_json::from_value::<MissionBudget>(v.clone()).ok());
            let autonomy_tier = opt_arg_str(&args, &["autonomy_tier"]).map(AutonomyTier::from_db);
            let auto_start = args
                .get("auto_start")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);

            let create_req = CreateMissionRequest {
                title: opt_arg_str(&args, &["title"]).map(str::to_string),
                goal: goal.to_string(),
                mode,
                source: Some(MissionSource::Api),
                source_ref: Some("voice_realtime_bridge".to_string()),
                idempotency_key: opt_arg_str(&args, &["idempotency_key"]).map(str::to_string),
                owner_agent_id: Some(owner_agent_id),
                coordinator_thread_id: opt_arg_str(&args, &["coordinator_thread_id", "thread_id"])
                    .map(str::to_string),
                working_directory: opt_arg_str(&args, &["working_directory"]).map(str::to_string),
                model: opt_arg_str(&args, &["model"]).map(str::to_string),
                autonomy_tier,
                priority: opt_arg_str(&args, &["priority"]).map(str::to_string),
                budget,
                workers: Vec::new(),
                task_ids: Vec::new(),
                auto_start,
                metadata: json!({ "via": "voice_realtime_bridge" }),
            };

            let svc = MissionService::new(Arc::clone(&rt));
            match svc.create_mission(create_req, None).await {
                Ok(resp) => {
                    let spoken = format!(
                        "Started mission {}.",
                        clip_spoken_label(&resp.mission.title, 60)
                    );
                    (
                        StatusCode::CREATED,
                        Json(RealtimeVoiceToolCallResponse {
                            ok: true,
                            tool,
                            spoken_summary: Some(spoken),
                            result: Some(json!(resp)),
                            error: None,
                        }),
                    )
                        .into_response()
                }
                Err(err) => (
                    StatusCode::BAD_REQUEST,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: None,
                        result: None,
                        error: Some(sanitize_error_text(&err.to_string())),
                    }),
                )
                    .into_response(),
            }
        }

        "resume_mission" => {
            let Some(mission_id) = opt_arg_str(&args, &["mission_id", "id"]) else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: None,
                        result: None,
                        error: Some("`mission_id` is required to resume a mission".to_string()),
                    }),
                )
                    .into_response();
            };

            let (spec, eval_ctx) = build_voice_bridge_policy_spec(&rt, "jarvis");
            if let Some((reason, _risk, _cat)) = rt.policy.evaluate_control_plane_gate(
                &spec,
                &eval_ctx,
                "jarvis_mission_resume",
                &args,
            ) {
                return (
                    StatusCode::FORBIDDEN,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: Some(
                            "Resuming a budget-paused mission or raising its budget cap requires confirmation in the Jarvis UI.".to_string(),
                        ),
                        result: None,
                        error: Some(format!("Blocked by PolicyEngine: {reason}")),
                    }),
                )
                    .into_response();
            }

            let resume_req = ResumeMissionRequest {
                instruction: opt_arg_str(&args, &["instruction"]).map(str::to_string),
                budget_override: None,
                retry_interrupted_steps: args
                    .get("retry_interrupted_steps")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true),
            };

            let svc = MissionService::new(Arc::clone(&rt));
            match svc.resume_mission(mission_id, resume_req).await {
                Ok(mission) => {
                    let spoken = format!(
                        "Resumed mission {}.",
                        clip_spoken_label(&mission.title, 60)
                    );
                    (
                        StatusCode::OK,
                        Json(RealtimeVoiceToolCallResponse {
                            ok: true,
                            tool,
                            spoken_summary: Some(spoken),
                            result: Some(json!(mission)),
                            error: None,
                        }),
                    )
                        .into_response()
                }
                Err(err) => {
                    let msg = sanitize_error_text(&err.to_string());
                    let status = if msg.contains("not found") {
                        StatusCode::NOT_FOUND
                    } else if msg.contains("cannot be resumed")
                        || msg.contains("invalid mission status")
                    {
                        StatusCode::CONFLICT
                    } else {
                        StatusCode::BAD_REQUEST
                    };
                    (
                        status,
                        Json(RealtimeVoiceToolCallResponse {
                            ok: false,
                            tool,
                            spoken_summary: None,
                            result: None,
                            error: Some(msg),
                        }),
                    )
                        .into_response()
                }
            }
        }

        "cancel_mission" => {
            let Some(mission_id) = opt_arg_str(&args, &["mission_id", "id"]) else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: None,
                        result: None,
                        error: Some("`mission_id` is required to cancel a mission".to_string()),
                    }),
                )
                    .into_response();
            };

            let reason = opt_arg_str(&args, &["reason"])
                .map(str::to_string)
                .or_else(|| Some("Canceled via voice command".to_string()));
            let svc = MissionService::new(Arc::clone(&rt));
            match svc
                .cancel_mission(mission_id, CancelMissionRequest { reason })
                .await
            {
                Ok(mission) => {
                    let spoken = format!(
                        "Canceled mission {}.",
                        clip_spoken_label(&mission.title, 60)
                    );
                    (
                        StatusCode::OK,
                        Json(RealtimeVoiceToolCallResponse {
                            ok: true,
                            tool,
                            spoken_summary: Some(spoken),
                            result: Some(json!(mission)),
                            error: None,
                        }),
                    )
                        .into_response()
                }
                Err(err) => {
                    let msg = sanitize_error_text(&err.to_string());
                    let status = if msg.contains("not found") {
                        StatusCode::NOT_FOUND
                    } else if msg.contains("invalid mission status") {
                        StatusCode::CONFLICT
                    } else {
                        StatusCode::BAD_REQUEST
                    };
                    (
                        status,
                        Json(RealtimeVoiceToolCallResponse {
                            ok: false,
                            tool,
                            spoken_summary: None,
                            result: None,
                            error: Some(msg),
                        }),
                    )
                        .into_response()
                }
            }
        }

        "list_pending_approvals" => match rt.db.list_approvals(true) {
            Ok(approvals) => {
                let spoken = if approvals.is_empty() {
                    "You have no pending approvals.".to_string()
                } else if approvals.len() == 1 {
                    format!(
                        "One pending approval: {} on {}.",
                        clip_spoken_label(&approvals[0].tool_name, 40),
                        clip_spoken_label(&approvals[0].agent_id, 32)
                    )
                } else {
                    format!("You have {} pending approvals.", approvals.len())
                };
                (
                    StatusCode::OK,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: true,
                        tool,
                        spoken_summary: Some(spoken),
                        result: Some(json!({ "approvals": approvals })),
                        error: None,
                    }),
                )
                    .into_response()
            }
            Err(err) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(RealtimeVoiceToolCallResponse {
                    ok: false,
                    tool,
                    spoken_summary: None,
                    result: None,
                    error: Some(sanitize_error_text(&err.to_string())),
                }),
            )
                .into_response(),
        },

        "decide_approval" => {
            let Some(approval_id) = opt_arg_str(&args, &["approval_id", "id"]) else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: None,
                        result: None,
                        error: Some("`approval_id` is required to decide an approval".to_string()),
                    }),
                )
                    .into_response();
            };
            let Some(approved) = args.get("approved").and_then(|v| v.as_bool()) else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: None,
                        result: None,
                        error: Some("boolean `approved` field is required".to_string()),
                    }),
                )
                    .into_response();
            };

            let decision_req = ApprovalDecisionRequest {
                approved,
                note: opt_arg_str(&args, &["note"])
                    .map(str::to_string)
                    .or_else(|| {
                        Some(if approved {
                            "Approved via voice realtime bridge".to_string()
                        } else {
                            "Rejected via voice realtime bridge".to_string()
                        })
                    }),
                scope: Some(
                    opt_arg_str(&args, &["scope"])
                        .unwrap_or("once")
                        .to_string(),
                ),
                grant_rule: None,
            };

            match rt
                .resolve_approval_decision(approval_id, &decision_req)
                .await
            {
                Ok(record) => {
                    let spoken = if approved {
                        format!("Approved {}.", clip_spoken_label(&record.tool_name, 40))
                    } else {
                        format!("Rejected {}.", clip_spoken_label(&record.tool_name, 40))
                    };
                    (
                        StatusCode::OK,
                        Json(RealtimeVoiceToolCallResponse {
                            ok: true,
                            tool,
                            spoken_summary: Some(spoken),
                            result: Some(json!(record)),
                            error: None,
                        }),
                    )
                        .into_response()
                }
                Err(err) => (
                    StatusCode::BAD_REQUEST,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: None,
                        result: None,
                        error: Some(sanitize_error_text(&err.to_string())),
                    }),
                )
                    .into_response(),
            }
        }

        _ => (
            StatusCode::FORBIDDEN,
            Json(RealtimeVoiceToolCallResponse {
                ok: false,
                tool,
                spoken_summary: None,
                result: None,
                error: Some("Tool is not permitted on the realtime voice bridge".to_string()),
            }),
        )
            .into_response(),
    }
}
