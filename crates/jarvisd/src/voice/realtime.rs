use super::briefing::{build_mission_voice_briefing, clip_spoken_label};
use super::types::{
    resolve_realtime_gemini_secret, resolve_realtime_openai_secret, sanitize_error_text,
    RealtimeSessionRequest, RealtimeSessionResponse, RealtimeTranscriptRequest,
    RealtimeTranscriptResponse, RealtimeVoiceToolCallRequest, RealtimeVoiceToolCallResponse,
    ALLOWED_REALTIME_VOICE_TOOLS, DEFAULT_GEMINI_LIVE_MODEL, DEFAULT_GEMINI_LIVE_VOICE,
    DEFAULT_OPENAI_REALTIME_MODEL, DEFAULT_OPENAI_REALTIME_VOICE, REALTIME_SESSION_TIMEOUT_SECS,
    SUPPORTED_GEMINI_LIVE_VOICES, SUPPORTED_OPENAI_REALTIME_VOICES,
};
use crate::db::missions::MissionListFilter;
use crate::missions::MissionService;
use crate::policy::{PolicyCallSource, PolicyEvalContext, PolicyRequest};
use crate::providers::{
    read_response_text_capped, send_with_retry, DEFAULT_MAX_HTTP_RETRIES, MAX_JSON_RESPONSE_BYTES,
};
use crate::state::AgentRuntime;
use crate::workforce::resolve_for_agent;
use anyhow::{anyhow, Context, Result};
use axum::extract::ws::{CloseFrame as AxumCloseFrame, Message as AxumMsg, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use futures_util::{SinkExt, StreamExt};
use jarvis_core::config::VoiceConfig;
use jarvis_core::{
    ActionCategory, AgentDefinition, AgentFrontmatter, AgentPermissions, ApprovalDecisionRequest,
    AutonomyTier, BusEvent, CancelMissionRequest, ContextRequest, ContextZone, ContinuitySignal,
    CorrelationContext, CreateMissionRequest, EventKind, InjectionProfile, MemoryCategory,
    MemoryVisibility, MissionBudget, MissionMode, MissionSource, MissionStatus, PolicyDecision,
    ResumeMissionRequest, RiskLevel, RunStatus, TriggerSpec,
};
use reqwest::Client;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::warn;
use uuid::Uuid;

/// Authenticated local daemon WebSocket proxy path for Gemini Live (`SEC-01`).
pub const GEMINI_LIVE_WS_PROXY_PATH: &str = "/ws/voice/realtime/gemini";

const MAX_RECENT_THREAD_TURNS: usize = 6;
const MAX_TURN_SNIPPET_CHARS: usize = 280;
const MAX_THREAD_CONTEXT_CHARS: usize = 1600;
const MAX_TRANSCRIPT_TEXT_CHARS: usize = 16_000;
const MIN_CONTINUITY_TRANSCRIPT_CHARS: usize = 20;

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

fn truncate_chars_with_ellipsis(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() <= max_chars {
        return raw.to_string();
    }
    let keep = max_chars.saturating_sub(3);
    let prefix: String = raw.chars().take(keep).collect();
    format!("{prefix}...")
}

fn truncate_utf8_bytes(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_string();
    }
    let mut out = String::new();
    for ch in raw.chars() {
        if out.len() + ch.len_utf8() > max_bytes {
            break;
        }
        out.push(ch);
    }
    out
}

fn format_recent_thread_turns(
    rt: &AgentRuntime,
    thread_id: &str,
) -> (Option<String>, Option<String>) {
    let Ok(messages) = rt.db.list_messages(thread_id, 64) else {
        return (None, None);
    };
    let turns: Vec<_> = messages
        .into_iter()
        .filter(|m| (m.role == "user" || m.role == "assistant") && !m.content.trim().is_empty())
        .collect();
    if turns.is_empty() {
        return (None, None);
    }

    let start = turns.len().saturating_sub(MAX_RECENT_THREAD_TURNS);
    let slice = &turns[start..];

    let mut latest_user_hint: Option<String> = None;
    let mut formatted_lines: Vec<String> = Vec::with_capacity(slice.len());
    for msg in slice {
        let redacted = crate::redact::redact_str(&msg.content);
        let compact = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
        if compact.is_empty() {
            continue;
        }
        let clipped = truncate_chars_with_ellipsis(&compact, MAX_TURN_SNIPPET_CHARS);
        if msg.role == "user" {
            latest_user_hint = Some(clipped.clone());
        }
        let speaker = if msg.role == "user" {
            "User"
        } else {
            "Assistant"
        };
        formatted_lines.push(format!("- {speaker}: {clipped}"));
    }

    if formatted_lines.is_empty() {
        return (None, None);
    }

    // Enforce bounded character budget while retaining the most recent turns.
    let mut kept_rev: Vec<String> = Vec::new();
    let mut total_chars = 0usize;
    for line in formatted_lines.into_iter().rev() {
        let line_len = line.chars().count() + 1;
        if !kept_rev.is_empty() && total_chars + line_len > MAX_THREAD_CONTEXT_CHARS {
            break;
        }
        total_chars += line_len;
        kept_rev.push(line);
    }
    kept_rev.reverse();

    let snippet = format!(
        "Recent conversation context (most recent turns):\n{}",
        kept_rev.join("\n")
    );
    (Some(snippet), latest_user_hint)
}

pub(super) async fn build_realtime_voice_instructions(
    rt: &AgentRuntime,
    thread_id: Option<&str>,
) -> String {
    let jarvis_agent = rt.get_agent("jarvis").ok();
    let mut sections = vec![resolve_base_realtime_voice_instructions(jarvis_agent.as_ref())];

    let clean_thread_id = thread_id.map(str::trim).filter(|s| !s.is_empty());
    let thread = clean_thread_id.and_then(|tid| rt.db.get_thread(tid).ok().flatten());
    let (recent_turns_snippet, latest_user_hint) = match clean_thread_id {
        Some(tid) => format_recent_thread_turns(rt, tid),
        None => (None, None),
    };

    let continuity_cfg = rt.continuity_config();
    if continuity_cfg.enabled {
        let workdir = thread
            .as_ref()
            .and_then(|t| t.working_directory.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| rt.current_default_working_directory());
        let scope = jarvis_core::infer_scope_from_context(Some(&workdir), &json!({}));
        let zone = jarvis_core::infer_zone_from_context(
            Some(&workdir),
            Some(&scope),
            &continuity_cfg.default_zone,
        );
        // Strictly respect zone isolation: never mix Personal into Enterprise (or vice versa).
        let allowed_zones = match zone {
            ContextZone::Global => vec![ContextZone::Global],
            other => vec![ContextZone::Global, other],
        };
        let mut allowed_scopes = vec!["global".to_string(), "workspace".to_string()];
        if !scope.is_empty() && !allowed_scopes.contains(&scope) {
            allowed_scopes.push(scope);
        }

        let user_prompt = match latest_user_hint {
            Some(hint) => format!(
                "Live executive voice call continuing thread. Latest user topic: {hint}"
            ),
            None => "Live executive voice call starting. Surface current focus, open loops, and upcoming deadlines.".to_string(),
        };

        let req = ContextRequest {
            agent_id: "jarvis".to_string(),
            thread_id: clean_thread_id.map(str::to_string),
            run_id: None,
            mission_id: thread.as_ref().and_then(|t| t.mission_id.clone()),
            user_prompt,
            working_directory: Some(workdir),
            zone,
            allowed_zones,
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
            Ok(rendered) if !rendered.prompt_block.trim().is_empty() => {
                sections.push(rendered.prompt_block.trim().to_string());
            }
            Ok(_) => {}
            Err(err) => {
                warn!(%err, "Failed to prepare SpokenExecutive continuity context for voice session");
            }
        }
    }

    if let Some(snippet) = recent_turns_snippet {
        sections.push(snippet);
    }

    sections.join("\n\n")
}

/// Records a billable voice operation (STT, TTS, Realtime session creation) into `usage_records`.
pub(super) fn record_voice_usage(
    rt: &AgentRuntime,
    thread_id: Option<&str>,
    interaction_type: &str,
    model: &str,
    input_tokens: u64,
    output_tokens: u64,
    duration_ms: Option<u64>,
) {
    let resolved_thread = thread_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|tid| rt.db.get_thread(tid).ok().flatten())
        .or_else(|| {
            rt.db
                .get_or_create_main_stream_thread(
                    Some(&rt.current_default_working_directory()),
                    &rt.default_enabled_mcp_names(),
                )
                .ok()
        });
    let Some(thread) = resolved_thread else {
        warn!(
            interaction_type,
            model, "failed to resolve thread for voice usage metering"
        );
        return;
    };
    let corr_id = Uuid::new_v4().to_string();
    let run = match rt.db.create_run_with_meta(
        &thread.agent_id,
        &thread.id,
        &corr_id,
        interaction_type,
        false,
        0,
    ) {
        Ok(r) => r,
        Err(err) => {
            warn!(
                %err,
                interaction_type, model, "failed to create run for voice usage metering"
            );
            return;
        }
    };
    let _ = rt.db.update_run(&run.id, RunStatus::Completed, 1, None);
    let input = crate::db::UsageRecordInput {
        thread_id: thread.id,
        run_id: run.id,
        agent_id: thread.agent_id,
        subagent_id: None,
        model: model.to_string(),
        is_byok: true,
        interaction_type: Some(interaction_type.to_string()),
        initiator: Some("voice".to_string()),
        input_tokens,
        output_tokens,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        premium_cost: None,
        nano_aiu: None,
        ai_credits_status: None,
        duration_ms,
        api_call_id: Some(corr_id),
    };
    if let Err(err) = rt.db.insert_usage_record(&input) {
        warn!(%err, interaction_type, model, "failed to persist voice usage record");
    }
}

async fn mint_openai_realtime_session(
    client: &Client,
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

    let auth_header = format!("Bearer {}", api_key.trim());
    let deadline = Instant::now() + Duration::from_secs(REALTIME_SESSION_TIMEOUT_SECS);
    let resp = send_with_retry(DEFAULT_MAX_HTTP_RETRIES, Some(deadline), |rem| {
        let timeout = rem
            .map(|r| r.min(Duration::from_secs(REALTIME_SESSION_TIMEOUT_SECS)).max(Duration::from_millis(100)))
            .unwrap_or_else(|| Duration::from_secs(REALTIME_SESSION_TIMEOUT_SECS));
        client
            .post(&sessions_url)
            .timeout(timeout)
            .header(reqwest::header::AUTHORIZATION, &auth_header)
            .json(&payload)
    })
    .await
    .map_err(|err| {
        anyhow!(
            "OpenAI Realtime session request failed: {}",
            sanitize_error_text(&err.to_string())
        )
    })?;

    let status = resp.status();
    let raw_text = if status.is_success() {
        read_response_text_capped(resp, MAX_JSON_RESPONSE_BYTES, "OpenAI Realtime session").await?
    } else {
        read_response_text_capped(
            resp,
            MAX_JSON_RESPONSE_BYTES,
            "OpenAI Realtime session error",
        )
        .await
        .unwrap_or_default()
    };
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

/// Builds a Gemini Live session pointing at the authenticated local daemon WebSocket proxy
/// (`/ws/voice/realtime/gemini`). NEVER exposes the raw long-lived Gemini API key to browsers.
fn build_gemini_live_session(
    model: &str,
    voice: &str,
    instructions: String,
) -> RealtimeSessionResponse {
    let tools = build_realtime_voice_tools_gemini();
    RealtimeSessionResponse {
        provider: "gemini".to_string(),
        transport: "websocket".to_string(),
        model: model.to_string(),
        voice: voice.to_string(),
        client_secret: None,
        expires_at: None,
        endpoint_url: None,
        ws_url: Some(GEMINI_LIVE_WS_PROXY_PATH.to_string()),
        api_key_ephemeral_token_or_ws_auth: None,
        instructions,
        tools,
    }
}

fn build_gemini_upstream_ws_url(base_url: &str, api_key: &str) -> String {
    let base = build_gemini_live_ws_url(base_url);
    let trimmed_key = api_key.trim();
    if let Ok(mut parsed) = reqwest::Url::parse(&base) {
        parsed.query_pairs_mut().append_pair("key", trimmed_key);
        return parsed.to_string();
    }
    let sep = if base.contains('?') { '&' } else { '?' };
    format!("{base}{sep}key={trimmed_key}")
}

fn axum_close_to_tg(
    frame: Option<AxumCloseFrame<'static>>,
) -> Option<tokio_tungstenite::tungstenite::protocol::CloseFrame<'static>> {
    use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
    use tokio_tungstenite::tungstenite::protocol::CloseFrame as TgCloseFrame;
    frame.map(|f| TgCloseFrame {
        code: CloseCode::from(f.code),
        reason: f.reason,
    })
}

fn tg_close_to_axum(
    frame: Option<tokio_tungstenite::tungstenite::protocol::CloseFrame<'static>>,
) -> Option<AxumCloseFrame<'static>> {
    frame.map(|f| AxumCloseFrame {
        code: u16::from(f.code),
        reason: f.reason,
    })
}

async fn proxy_gemini_live_ws(mut client_socket: WebSocket, upstream_url: String) {
    use tokio_tungstenite::tungstenite::Message as TgMsg;

    let upstream_ws = match tokio_tungstenite::connect_async(&upstream_url).await {
        Ok((ws, _)) => ws,
        Err(err) => {
            let safe = sanitize_error_text(&err.to_string());
            warn!(error = %safe, "Failed to open upstream Gemini Live WebSocket");
            let _ = client_socket
                .send(AxumMsg::Close(Some(AxumCloseFrame {
                    code: 1011,
                    reason: Cow::Owned(truncate_utf8_bytes(&safe, 120)),
                })))
                .await;
            let _ = client_socket.close().await;
            return;
        }
    };

    let (mut client_sink, mut client_stream) = client_socket.split();
    let (mut upstream_sink, mut upstream_stream) = upstream_ws.split();

    loop {
        tokio::select! {
            client_frame = client_stream.next() => {
                match client_frame {
                    Some(Ok(AxumMsg::Text(text))) => {
                        if upstream_sink.send(TgMsg::Text(text)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(AxumMsg::Binary(bytes))) => {
                        if upstream_sink.send(TgMsg::Binary(bytes)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(AxumMsg::Ping(payload))) => {
                        if upstream_sink.send(TgMsg::Ping(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(AxumMsg::Pong(payload))) => {
                        if upstream_sink.send(TgMsg::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(AxumMsg::Close(frame))) => {
                        let _ = upstream_sink.send(TgMsg::Close(axum_close_to_tg(frame))).await;
                        break;
                    }
                    Some(Err(_)) | None => {
                        let _ = upstream_sink.send(TgMsg::Close(None)).await;
                        break;
                    }
                }
            }
            upstream_frame = upstream_stream.next() => {
                match upstream_frame {
                    Some(Ok(TgMsg::Text(text))) => {
                        if client_sink.send(AxumMsg::Text(text)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(TgMsg::Binary(bytes))) => {
                        if client_sink.send(AxumMsg::Binary(bytes)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(TgMsg::Ping(payload))) => {
                        if client_sink.send(AxumMsg::Ping(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(TgMsg::Pong(payload))) => {
                        if client_sink.send(AxumMsg::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(TgMsg::Close(frame))) => {
                        let _ = client_sink.send(AxumMsg::Close(tg_close_to_axum(frame))).await;
                        break;
                    }
                    Some(Ok(TgMsg::Frame(_))) => {}
                    Some(Err(err)) => {
                        let safe = sanitize_error_text(&err.to_string());
                        warn!(error = %safe, "Upstream Gemini Live WebSocket read error");
                        let _ = client_sink
                            .send(AxumMsg::Close(Some(AxumCloseFrame {
                                code: 1011,
                                reason: Cow::Owned(truncate_utf8_bytes(&safe, 120)),
                            })))
                            .await;
                        break;
                    }
                    None => {
                        let _ = client_sink.send(AxumMsg::Close(None)).await;
                        break;
                    }
                }
            }
        }
    }

    let _ = upstream_sink.close().await;
    let _ = client_sink.close().await;
}

/// Authenticated WebSocket proxy for Gemini Live (`GET /ws/voice/realtime/gemini`).
/// Injects the stored Gemini API key server-side when connecting upstream so the key
/// never enters browser responses, browser memory, or client WebSocket URLs.
pub(super) async fn ws_gemini_live_proxy(
    ws: WebSocketUpgrade,
    State(rt): State<Arc<AgentRuntime>>,
) -> impl IntoResponse {
    let voice_cfg = rt.voice_config();
    let Some((_, api_key)) = resolve_realtime_gemini_secret(&rt, &voice_cfg) else {
        return realtime_unavailable_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "Gemini Live Voice is not configured (checked VOICE_GEMINI_API_KEY and GEMINI_API_KEY).",
        );
    };
    let upstream_url = build_gemini_upstream_ws_url(&voice_cfg.gemini_base_url, &api_key);
    ws.on_upgrade(move |socket| proxy_gemini_live_ws(socket, upstream_url))
        .into_response()
}

pub(super) async fn create_realtime_session(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<RealtimeSessionRequest>,
) -> impl IntoResponse {
    let started = Instant::now();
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

    let candidates: Vec<(&'static str, String)> = match requested.as_str() {
        "openai" => match openai_secret {
            Some((_, key)) => vec![("openai", key)],
            None => {
                return realtime_unavailable_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "OpenAI Realtime Voice is not configured (checked VOICE_OPENAI_API_KEY and JARVIS_OPENAI_API_KEY). Configure an OpenAI key in Settings -> Voice or Settings -> Secrets, or use Turn-Based Voice.",
                );
            }
        },
        "gemini" => match gemini_secret {
            Some((_, key)) => vec![("gemini", key)],
            None => {
                return realtime_unavailable_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Gemini Live Voice is not configured (checked VOICE_GEMINI_API_KEY and GEMINI_API_KEY). Configure a Gemini key in Settings -> Voice or Settings -> Secrets, or use Turn-Based Voice.",
                );
            }
        },
        "auto" => {
            let prefer_gemini = voice_cfg.stt_provider.trim().eq_ignore_ascii_case("gemini");
            let mut list = Vec::new();
            if prefer_gemini {
                if let Some((_, key)) = gemini_secret {
                    list.push(("gemini", key));
                }
                if let Some((_, key)) = openai_secret {
                    list.push(("openai", key));
                }
            } else {
                if let Some((_, key)) = openai_secret {
                    list.push(("openai", key));
                }
                if let Some((_, key)) = gemini_secret {
                    list.push(("gemini", key));
                }
            }
            if list.is_empty() {
                return realtime_unavailable_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "No live realtime voice provider is configured (checked VOICE_OPENAI_API_KEY / JARVIS_OPENAI_API_KEY and VOICE_GEMINI_API_KEY / GEMINI_API_KEY). Falling back to Turn-Based Voice.",
                );
            }
            list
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

    let instructions = build_realtime_voice_instructions(&rt, req.thread_id.as_deref()).await;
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

    let mut errors: Vec<String> = Vec::new();
    for (idx, (provider, api_key)) in candidates.into_iter().enumerate() {
        // Only apply an explicit model override to the first candidate if provider matches;
        // when falling back in `auto` mode from OpenAI to Gemini, use the fallback's default model.
        let model_override = if idx == 0 {
            req.model.as_deref()
        } else {
            None
        };
        match provider {
            "openai" => {
                let model = sanitize_realtime_model(model_override, DEFAULT_OPENAI_REALTIME_MODEL);
                let voice = sanitize_openai_realtime_voice(requested_voice);
                match mint_openai_realtime_session(
                    rt.providers.http_client(),
                    &voice_cfg,
                    &api_key,
                    &model,
                    &voice,
                    instructions.clone(),
                )
                .await
                {
                    Ok(session) => {
                        let duration_ms = started.elapsed().as_millis() as u64;
                        record_voice_usage(
                            &rt,
                            req.thread_id.as_deref(),
                            "voice_realtime",
                            &format!("voice:realtime:openai:{model}"),
                            0,
                            0,
                            Some(duration_ms),
                        );
                        return (StatusCode::OK, headers, Json(session)).into_response();
                    }
                    Err(err) => {
                        let safe = sanitize_error_text(&err.to_string());
                        warn!(
                            provider = "openai",
                            error = %safe,
                            "Failed to mint OpenAI Realtime session"
                        );
                        errors.push(format!("openai: {safe}"));
                    }
                }
            }
            "gemini" => {
                let model = sanitize_realtime_model(model_override, DEFAULT_GEMINI_LIVE_MODEL);
                let voice = sanitize_gemini_live_voice(requested_voice);
                let session = build_gemini_live_session(&model, &voice, instructions.clone());
                let duration_ms = started.elapsed().as_millis() as u64;
                record_voice_usage(
                    &rt,
                    req.thread_id.as_deref(),
                    "voice_realtime",
                    &format!("voice:realtime:gemini:{model}"),
                    0,
                    0,
                    Some(duration_ms),
                );
                return (StatusCode::OK, headers, Json(session)).into_response();
            }
            _ => continue,
        }
    }

    let combined = if errors.is_empty() {
        "No live realtime voice provider is configured.".to_string()
    } else {
        sanitize_error_text(&errors.join(" | "))
    };
    realtime_unavailable_response(StatusCode::BAD_GATEWAY, combined)
}

/// Persists a finalized Realtime Voice turn (`POST /api/voice/realtime/transcript`),
/// publishes a durable `EventKind::MessagePosted` event for live UI synchronization,
/// and triggers asynchronous Continuity ingestion.
pub(super) async fn persist_realtime_transcript(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<RealtimeTranscriptRequest>,
) -> impl IntoResponse {
    let thread_id = req.thread_id.trim();
    if thread_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "`thread_id` is required" })),
        )
            .into_response();
    }

    let role = req.role.trim().to_ascii_lowercase();
    if role != "user" && role != "assistant" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "`role` must be \"user\" or \"assistant\""
            })),
        )
            .into_response();
    }

    let raw_text = req.text.trim();
    if raw_text.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "`text` must be non-empty" })),
        )
            .into_response();
    }

    let thread = match rt.db.get_thread(thread_id) {
        Ok(Some(t)) => t,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "ok": false, "error": format!("thread `{thread_id}` not found") })),
            )
                .into_response();
        }
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": sanitize_error_text(&err.to_string()) })),
            )
                .into_response();
        }
    };

    let redacted_full = crate::redact::redact_str(raw_text);
    let persisted_text: String = redacted_full
        .trim()
        .chars()
        .take(MAX_TRANSCRIPT_TEXT_CHARS)
        .collect();
    if persisted_text.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "`text` must be non-empty" })),
        )
            .into_response();
    }

    let msg_agent_id = if role == "assistant" {
        Some(thread.agent_id.clone())
    } else {
        None
    };

    let msg = match rt.db.append_message_with_agent(
        thread_id,
        &role,
        &persisted_text,
        msg_agent_id,
        None,
        None,
        None,
    ) {
        Ok(m) => m,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": sanitize_error_text(&err.to_string()) })),
            )
                .into_response();
        }
    };

    let provider = req
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let bus_event = BusEvent::new(
        format!("thread.{thread_id}.message"),
        EventKind::MessagePosted,
        Some(thread.agent_id.clone()),
        Some(thread_id.to_string()),
        None,
        CorrelationContext::root(),
        json!({
            "role": role,
            "message": msg,
            "source": "voice_realtime",
            "provider": provider,
        }),
    );
    let signal_event_id = bus_event.id.clone();
    let occurred_at = bus_event.created_at;
    let _ = rt.bus.publish(bus_event);

    let continuity_cfg = rt.continuity_config();
    if continuity_cfg.enabled && persisted_text.chars().count() >= MIN_CONTINUITY_TRANSCRIPT_CHARS {
        let workdir = thread
            .working_directory
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| rt.current_default_working_directory());
        let scope = jarvis_core::infer_scope_from_context(Some(&workdir), &json!({}));
        let zone = jarvis_core::infer_zone_from_context(
            Some(&workdir),
            Some(&scope),
            &continuity_cfg.default_zone,
        );
        let speaker = if role == "user" { "User" } else { "Assistant" };
        let signal = ContinuitySignal {
            event_id: signal_event_id,
            source_kind: "voice_realtime_transcript".to_string(),
            agent_id: Some(thread.agent_id.clone()),
            thread_id: Some(thread_id.to_string()),
            run_id: None,
            mission_id: thread.mission_id.clone(),
            zone,
            scope,
            title: Some(thread.title.clone()),
            text: format!("{speaker}: {persisted_text}"),
            metadata: json!({
                "role": role,
                "provider": provider,
                "message_id": msg.id,
                "working_directory": workdir,
            }),
            occurred_at,
        };
        let rt_bg = Arc::clone(&rt);
        tokio::spawn(async move {
            if let Err(err) = rt_bg.continuity.ingest_signal(signal).await {
                warn!(%err, "Continuity ingestion failed for realtime voice transcript");
            }
        });
    }

    (
        StatusCode::CREATED,
        Json(RealtimeTranscriptResponse {
            ok: true,
            message: msg,
        }),
    )
        .into_response()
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
            skills: Vec::new(),
            disabled_skills: Vec::new(),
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

#[allow(clippy::too_many_arguments)]
fn emit_voice_tool_audit(
    rt: &AgentRuntime,
    correlation: &CorrelationContext,
    tool: &str,
    ok: bool,
    status: StatusCode,
    policy_blocked: bool,
    mission_id: Option<String>,
    detail: Option<&str>,
) {
    let safe_tool = if tool.trim().is_empty() {
        "unknown"
    } else {
        tool.trim()
    };
    let kind = if policy_blocked {
        EventKind::PolicyDecisionRecorded
    } else {
        EventKind::ToolCallCompleted
    };
    let event = BusEvent::new(
        format!("voice.realtime.tool.{safe_tool}"),
        kind,
        Some("jarvis".to_string()),
        None,
        None,
        correlation.clone(),
        json!({
            "source": "voice_realtime_bridge",
            "tool": safe_tool,
            "ok": ok,
            "status_code": status.as_u16(),
            "policy_blocked": policy_blocked,
            "detail": detail.map(sanitize_error_text),
        }),
    )
    .with_mission_id(mission_id);
    if let Err(err) = rt.bus.publish(event) {
        warn!(%err, tool = safe_tool, "failed to publish realtime voice tool audit event");
    }
}

pub(super) async fn realtime_tool_call(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<RealtimeVoiceToolCallRequest>,
) -> impl IntoResponse {
    let correlation = CorrelationContext::root();
    let tool = req.tool.trim().to_ascii_lowercase();
    if !ALLOWED_REALTIME_VOICE_TOOLS.contains(&tool.as_str()) {
        let err_msg = format!(
            "Tool `{}` is not permitted on the realtime voice bridge. Only scoped Mission and Gate control tools are allowed.",
            req.tool
        );
        emit_voice_tool_audit(
            &rt,
            &correlation,
            &tool,
            false,
            StatusCode::FORBIDDEN,
            true,
            None,
            Some(&err_msg),
        );
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "tool": req.tool,
                "error": err_msg,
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
                emit_voice_tool_audit(
                    &rt,
                    &correlation,
                    &tool,
                    true,
                    StatusCode::OK,
                    false,
                    None,
                    Some(&spoken),
                );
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
            Err(err) => {
                let safe = sanitize_error_text(&err.to_string());
                emit_voice_tool_audit(
                    &rt,
                    &correlation,
                    &tool,
                    false,
                    StatusCode::INTERNAL_SERVER_ERROR,
                    false,
                    None,
                    Some(&safe),
                );
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: None,
                        result: None,
                        error: Some(safe),
                    }),
                )
                    .into_response()
            }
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
                    emit_voice_tool_audit(
                        &rt,
                        &correlation,
                        &tool,
                        true,
                        StatusCode::OK,
                        false,
                        None,
                        Some(&spoken),
                    );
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
                Err(err) => {
                    let safe = sanitize_error_text(&err.to_string());
                    emit_voice_tool_audit(
                        &rt,
                        &correlation,
                        &tool,
                        false,
                        StatusCode::INTERNAL_SERVER_ERROR,
                        false,
                        None,
                        Some(&safe),
                    );
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(RealtimeVoiceToolCallResponse {
                            ok: false,
                            tool,
                            spoken_summary: None,
                            result: None,
                            error: Some(safe),
                        }),
                    )
                        .into_response()
                }
            }
        }

        "create_mission" => {
            let Some(goal) = opt_arg_str(&args, &["goal", "prompt", "description"]) else {
                let err_msg = "`goal` is required to create a mission".to_string();
                emit_voice_tool_audit(
                    &rt,
                    &correlation,
                    &tool,
                    false,
                    StatusCode::BAD_REQUEST,
                    false,
                    None,
                    Some(&err_msg),
                );
                return (
                    StatusCode::BAD_REQUEST,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: None,
                        result: None,
                        error: Some(err_msg),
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
                let err_msg = format!("Blocked by PolicyEngine: {reason}");
                emit_voice_tool_audit(
                    &rt,
                    &correlation,
                    &tool,
                    false,
                    StatusCode::FORBIDDEN,
                    true,
                    None,
                    Some(&err_msg),
                );
                return (
                    StatusCode::FORBIDDEN,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: Some(
                            "That mission requests elevated permissions or budget and needs confirmation in the Jarvis UI.".to_string(),
                        ),
                        result: None,
                        error: Some(err_msg),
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
                    let verb = if auto_start { "Started" } else { "Created" };
                    let spoken = format!(
                        "{verb} mission {}.",
                        clip_spoken_label(&resp.mission.title, 60)
                    );
                    emit_voice_tool_audit(
                        &rt,
                        &correlation,
                        &tool,
                        true,
                        StatusCode::CREATED,
                        false,
                        Some(resp.mission.id.clone()),
                        Some(&spoken),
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
                Err(err) => {
                    let safe = sanitize_error_text(&err.to_string());
                    emit_voice_tool_audit(
                        &rt,
                        &correlation,
                        &tool,
                        false,
                        StatusCode::BAD_REQUEST,
                        false,
                        None,
                        Some(&safe),
                    );
                    (
                        StatusCode::BAD_REQUEST,
                        Json(RealtimeVoiceToolCallResponse {
                            ok: false,
                            tool,
                            spoken_summary: None,
                            result: None,
                            error: Some(safe),
                        }),
                    )
                        .into_response()
                }
            }
        }

        "resume_mission" => {
            let Some(mission_id) = opt_arg_str(&args, &["mission_id", "id"]) else {
                let err_msg = "`mission_id` is required to resume a mission".to_string();
                emit_voice_tool_audit(
                    &rt,
                    &correlation,
                    &tool,
                    false,
                    StatusCode::BAD_REQUEST,
                    false,
                    None,
                    Some(&err_msg),
                );
                return (
                    StatusCode::BAD_REQUEST,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: None,
                        result: None,
                        error: Some(err_msg),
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
                let err_msg = format!("Blocked by PolicyEngine: {reason}");
                emit_voice_tool_audit(
                    &rt,
                    &correlation,
                    &tool,
                    false,
                    StatusCode::FORBIDDEN,
                    true,
                    Some(mission_id.to_string()),
                    Some(&err_msg),
                );
                return (
                    StatusCode::FORBIDDEN,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: Some(
                            "Resuming a budget-paused mission or raising its budget cap requires confirmation in the Jarvis UI.".to_string(),
                        ),
                        result: None,
                        error: Some(err_msg),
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
                    emit_voice_tool_audit(
                        &rt,
                        &correlation,
                        &tool,
                        true,
                        StatusCode::OK,
                        false,
                        Some(mission.id.clone()),
                        Some(&spoken),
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
                    emit_voice_tool_audit(
                        &rt,
                        &correlation,
                        &tool,
                        false,
                        status,
                        false,
                        Some(mission_id.to_string()),
                        Some(&msg),
                    );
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
                let err_msg = "`mission_id` is required to cancel a mission".to_string();
                emit_voice_tool_audit(
                    &rt,
                    &correlation,
                    &tool,
                    false,
                    StatusCode::BAD_REQUEST,
                    false,
                    None,
                    Some(&err_msg),
                );
                return (
                    StatusCode::BAD_REQUEST,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: None,
                        result: None,
                        error: Some(err_msg),
                    }),
                )
                    .into_response();
            };

            let (spec, eval_ctx) = build_voice_bridge_policy_spec(&rt, "jarvis");
            if let Some((reason, _risk, _cat)) = rt.policy.evaluate_control_plane_gate(
                &spec,
                &eval_ctx,
                "jarvis_mission_cancel",
                &args,
            ) {
                let err_msg = format!("Blocked by PolicyEngine: {reason}");
                emit_voice_tool_audit(
                    &rt,
                    &correlation,
                    &tool,
                    false,
                    StatusCode::FORBIDDEN,
                    true,
                    Some(mission_id.to_string()),
                    Some(&err_msg),
                );
                return (
                    StatusCode::FORBIDDEN,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: Some(
                            "Canceling that mission is restricted by policy and needs confirmation in the Jarvis UI.".to_string(),
                        ),
                        result: None,
                        error: Some(err_msg),
                    }),
                )
                    .into_response();
            }

            let policy_decision = rt
                .policy
                .evaluate(
                    &spec,
                    &eval_ctx,
                    &PolicyRequest {
                        source: PolicyCallSource::ControlPlaneAppTool,
                        tool_name: "jarvis_mission_cancel".to_string(),
                        arguments: args.clone(),
                        category: ActionCategory::ControlPlaneMutate,
                        risk: RiskLevel::Medium,
                        target_resource: Some(mission_id.to_string()),
                        harness_reason: None,
                    },
                )
                .await;
            if let PolicyDecision::Deny { reason, .. }
            | PolicyDecision::RequireApproval { reason, .. } = policy_decision
            {
                let err_msg = format!("Blocked by PolicyEngine: {reason}");
                emit_voice_tool_audit(
                    &rt,
                    &correlation,
                    &tool,
                    false,
                    StatusCode::FORBIDDEN,
                    true,
                    Some(mission_id.to_string()),
                    Some(&err_msg),
                );
                return (
                    StatusCode::FORBIDDEN,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: Some(
                            "Canceling that mission is restricted by policy and needs confirmation in the Jarvis UI.".to_string(),
                        ),
                        result: None,
                        error: Some(err_msg),
                    }),
                )
                    .into_response();
            }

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
                    emit_voice_tool_audit(
                        &rt,
                        &correlation,
                        &tool,
                        true,
                        StatusCode::OK,
                        false,
                        Some(mission.id.clone()),
                        Some(&spoken),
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
                    emit_voice_tool_audit(
                        &rt,
                        &correlation,
                        &tool,
                        false,
                        status,
                        false,
                        Some(mission_id.to_string()),
                        Some(&msg),
                    );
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
                emit_voice_tool_audit(
                    &rt,
                    &correlation,
                    &tool,
                    true,
                    StatusCode::OK,
                    false,
                    None,
                    Some(&spoken),
                );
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
            Err(err) => {
                let safe = sanitize_error_text(&err.to_string());
                emit_voice_tool_audit(
                    &rt,
                    &correlation,
                    &tool,
                    false,
                    StatusCode::INTERNAL_SERVER_ERROR,
                    false,
                    None,
                    Some(&safe),
                );
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: None,
                        result: None,
                        error: Some(safe),
                    }),
                )
                    .into_response()
            }
        },

        "decide_approval" => {
            let Some(approval_id) = opt_arg_str(&args, &["approval_id", "id"]) else {
                let err_msg = "`approval_id` is required to decide an approval".to_string();
                emit_voice_tool_audit(
                    &rt,
                    &correlation,
                    &tool,
                    false,
                    StatusCode::BAD_REQUEST,
                    false,
                    None,
                    Some(&err_msg),
                );
                return (
                    StatusCode::BAD_REQUEST,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: None,
                        result: None,
                        error: Some(err_msg),
                    }),
                )
                    .into_response();
            };
            let Some(approved) = args.get("approved").and_then(|v| v.as_bool()) else {
                let err_msg = "boolean `approved` field is required".to_string();
                emit_voice_tool_audit(
                    &rt,
                    &correlation,
                    &tool,
                    false,
                    StatusCode::BAD_REQUEST,
                    false,
                    None,
                    Some(&err_msg),
                );
                return (
                    StatusCode::BAD_REQUEST,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: None,
                        result: None,
                        error: Some(err_msg),
                    }),
                )
                    .into_response();
            };

            let requested_scope = opt_arg_str(&args, &["scope"])
                .unwrap_or("once")
                .to_ascii_lowercase();
            if requested_scope != "once" {
                let err_msg = format!(
                    "Voice approvals only support scope `once`; `{requested_scope}` approvals must be confirmed in the Jarvis UI."
                );
                emit_voice_tool_audit(
                    &rt,
                    &correlation,
                    &tool,
                    false,
                    StatusCode::FORBIDDEN,
                    true,
                    None,
                    Some(&err_msg),
                );
                return (
                    StatusCode::FORBIDDEN,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: Some(
                            "Session or standing approvals cannot be granted over voice. Please confirm in the Jarvis UI.".to_string(),
                        ),
                        result: None,
                        error: Some(err_msg),
                    }),
                )
                    .into_response();
            }

            let (spec, eval_ctx) = build_voice_bridge_policy_spec(&rt, "jarvis");
            if let Some((reason, _risk, _cat)) = rt.policy.evaluate_control_plane_gate(
                &spec,
                &eval_ctx,
                "jarvis_approval_decide",
                &args,
            ) {
                let err_msg = format!("Blocked by PolicyEngine: {reason}");
                emit_voice_tool_audit(
                    &rt,
                    &correlation,
                    &tool,
                    false,
                    StatusCode::FORBIDDEN,
                    true,
                    None,
                    Some(&err_msg),
                );
                return (
                    StatusCode::FORBIDDEN,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: Some(
                            "That approval decision is restricted by policy. Please review it in the Jarvis UI or Telegram.".to_string(),
                        ),
                        result: None,
                        error: Some(err_msg),
                    }),
                )
                    .into_response();
            }

            let policy_decision = rt
                .policy
                .evaluate(
                    &spec,
                    &eval_ctx,
                    &PolicyRequest {
                        source: PolicyCallSource::ControlPlaneAppTool,
                        tool_name: "jarvis_approval_decide".to_string(),
                        arguments: args.clone(),
                        category: ActionCategory::ControlPlaneMutate,
                        risk: RiskLevel::Medium,
                        target_resource: Some(approval_id.to_string()),
                        harness_reason: None,
                    },
                )
                .await;
            if let PolicyDecision::Deny { reason, .. }
            | PolicyDecision::RequireApproval { reason, .. } = policy_decision
            {
                let err_msg = format!("Blocked by PolicyEngine: {reason}");
                emit_voice_tool_audit(
                    &rt,
                    &correlation,
                    &tool,
                    false,
                    StatusCode::FORBIDDEN,
                    true,
                    None,
                    Some(&err_msg),
                );
                return (
                    StatusCode::FORBIDDEN,
                    Json(RealtimeVoiceToolCallResponse {
                        ok: false,
                        tool,
                        spoken_summary: Some(
                            "That approval decision is restricted by policy. Please review it in the Jarvis UI or Telegram.".to_string(),
                        ),
                        result: None,
                        error: Some(err_msg),
                    }),
                )
                    .into_response();
            }

            if approved {
                match rt.db.get_approval(approval_id) {
                    Ok(Some(existing)) => {
                        if let Some(risk @ (RiskLevel::High | RiskLevel::Critical)) = existing.risk
                        {
                            let err_msg = format!(
                                "Approval `{approval_id}` has {:?} risk and cannot be approved over autonomous voice; approve via the Jarvis UI or Telegram.",
                                risk
                            );
                            emit_voice_tool_audit(
                                &rt,
                                &correlation,
                                &tool,
                                false,
                                StatusCode::FORBIDDEN,
                                true,
                                existing.mission_id.clone(),
                                Some(&err_msg),
                            );
                            return (
                                StatusCode::FORBIDDEN,
                                Json(RealtimeVoiceToolCallResponse {
                                    ok: false,
                                    tool,
                                    spoken_summary: Some(
                                        "High-risk approvals cannot be granted over voice. Please review and approve this request in the Jarvis UI or Telegram.".to_string(),
                                    ),
                                    result: None,
                                    error: Some(err_msg),
                                }),
                            )
                                .into_response();
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        let safe = sanitize_error_text(&err.to_string());
                        emit_voice_tool_audit(
                            &rt,
                            &correlation,
                            &tool,
                            false,
                            StatusCode::INTERNAL_SERVER_ERROR,
                            false,
                            None,
                            Some(&safe),
                        );
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(RealtimeVoiceToolCallResponse {
                                ok: false,
                                tool,
                                spoken_summary: None,
                                result: None,
                                error: Some(safe),
                            }),
                        )
                            .into_response();
                    }
                }
            }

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
                scope: Some("once".to_string()),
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
                    emit_voice_tool_audit(
                        &rt,
                        &correlation,
                        &tool,
                        true,
                        StatusCode::OK,
                        false,
                        record.mission_id.clone(),
                        Some(&spoken),
                    );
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
                Err(err) => {
                    let safe = sanitize_error_text(&err.to_string());
                    emit_voice_tool_audit(
                        &rt,
                        &correlation,
                        &tool,
                        false,
                        StatusCode::BAD_REQUEST,
                        false,
                        None,
                        Some(&safe),
                    );
                    (
                        StatusCode::BAD_REQUEST,
                        Json(RealtimeVoiceToolCallResponse {
                            ok: false,
                            tool,
                            spoken_summary: None,
                            result: None,
                            error: Some(safe),
                        }),
                    )
                        .into_response()
                }
            }
        }

        _ => {
            let err_msg = "Tool is not permitted on the realtime voice bridge".to_string();
            emit_voice_tool_audit(
                &rt,
                &correlation,
                &tool,
                false,
                StatusCode::FORBIDDEN,
                true,
                None,
                Some(&err_msg),
            );
            (
                StatusCode::FORBIDDEN,
                Json(RealtimeVoiceToolCallResponse {
                    ok: false,
                    tool,
                    spoken_summary: None,
                    result: None,
                    error: Some(err_msg),
                }),
            )
                .into_response()
        }
    }
}
