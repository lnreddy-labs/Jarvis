use crate::db::missions::MissionListFilter;
use crate::missions::MissionService;
use crate::policy::{evaluate_control_plane_gate, PolicyEvalContext};
use crate::redact;
use crate::runtime::AgentRuntime;
use crate::secrets::SecretStore;
use crate::workforce::resolve_for_agent;
use anyhow::{anyhow, Context, Result};
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{header, HeaderName, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::{STANDARD as BASE64_STANDARD, STANDARD_NO_PAD};
use base64::Engine;
use jarvis_core::config::VoiceConfig;
use jarvis_core::{
    AgentDefinition, AgentFrontmatter, AgentPermissions, ApprovalDecisionRequest, ApprovalRecord,
    AutonomyTier, CancelMissionRequest, ContextRequest, ContextZone, CreateMissionRequest,
    InjectionProfile, MemoryCategory, MemoryVisibility, MissionBudget, MissionMode, MissionRecord,
    MissionSource, MissionStatus, ResumeMissionRequest, TriggerSpec,
};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::process::Command;
use tracing::warn;
use uuid::Uuid;

/// Maximum allowed decoded audio size for `POST /api/voice/transcribe` (15 MB).
pub const MAX_AUDIO_BYTES: usize = 15 * 1024 * 1024;

/// Maximum JSON request body size for `POST /api/voice/transcribe`
/// (~20 MB for 15 MB base64-encoded audio plus generous JSON envelope overhead).
const MAX_TRANSCRIBE_BODY_BYTES: usize = 22 * 1024 * 1024;

const STT_REQUEST_TIMEOUT_SECS: u64 = 60;
const TTS_REQUEST_TIMEOUT_SECS: u64 = 30;
const GEMINI_TRANSCRIBE_PROMPT: &str =
    "Transcribe the spoken audio verbatim. Output only the transcription text with no commentary or quotes.";

/// Maximum characters accepted for a single `POST /api/voice/speak` chunk.
pub const MAX_TTS_TEXT_CHARS: usize = 4096;

const DEFAULT_TTS_VOICE: &str = "nova";
const DEFAULT_OPENAI_TTS_MODEL: &str = "gpt-4o-mini-tts";
const FALLBACK_OPENAI_TTS_MODEL: &str = "tts-1";
const DEFAULT_CUSTOM_TTS_MODEL: &str = "tts-1";

const REALTIME_SESSION_TIMEOUT_SECS: u64 = 20;
pub const DEFAULT_OPENAI_REALTIME_MODEL: &str = "gpt-4o-realtime-preview";
pub const DEFAULT_OPENAI_REALTIME_VOICE: &str = "verse";
pub const DEFAULT_GEMINI_LIVE_MODEL: &str = "gemini-2.5-flash-native-audio-preview-12-2025";
pub const DEFAULT_GEMINI_LIVE_VOICE: &str = "Aoede";

const SUPPORTED_OPENAI_REALTIME_VOICES: &[&str] = &[
    "alloy", "ash", "ballad", "coral", "echo", "sage", "shimmer", "verse", "marin", "cedar",
];

const SUPPORTED_GEMINI_LIVE_VOICES: &[&str] = &[
    "Puck", "Charon", "Kore", "Fenrir", "Aoede", "Leda", "Orus", "Zephyr",
];

pub const JARVIS_REALTIME_VOICE_INSTRUCTIONS: &str = "\
You are Jarvis, the user's calm, sharp, concise Chief of Staff operating over a live full-duplex voice link. \
Respond naturally in 1 to 3 crisp spoken sentences unless the user explicitly asks for more detail. \
Never read raw JSON, UUIDs, file paths with long hashes, or markdown syntax aloud. \
You have scoped Mission & Gate control tools: mission_briefing, create_mission, list_missions, resume_mission, cancel_mission, list_pending_approvals, and decide_approval. \
Always call mission_briefing, list_missions, or list_pending_approvals before quoting statuses or IDs—never guess mission or approval state. \
Only call decide_approval after the user explicitly confirms approval or rejection by voice. \
If a tool is blocked by PolicyEngine or returns an error, briefly explain why and state the next step.";

pub const SUPPORTED_NEURAL_TTS_VOICES: &[&str] = &[
    "alloy", "ash", "coral", "echo", "fable", "nova", "onyx", "sage", "shimmer",
];

/// Strict allowlist for `POST /api/voice/realtime/tool-call`.
/// Realtime audio models may ONLY invoke scoped Mission & Gate control tools —
/// never arbitrary shell, filesystem, or host-execution tools.
pub const ALLOWED_REALTIME_VOICE_TOOLS: &[&str] = &[
    "mission_briefing",
    "create_mission",
    "list_missions",
    "resume_mission",
    "cancel_mission",
    "list_pending_approvals",
    "decide_approval",
];

fn default_tts_provider_browser() -> String {
    "browser".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VoiceStatusResponse {
    pub stt_available: bool,
    pub active_provider: String,
    pub available_providers: Vec<String>,
    pub azure_openai_available: bool,
    pub openai_stt_available: bool,
    pub gemini_stt_available: bool,
    pub custom_openai_available: bool,
    pub local_whisper_available: bool,
    pub default_auto_send: bool,
    pub default_auto_speak: bool,
    pub silence_timeout_ms: u64,
    #[serde(default)]
    pub tts_available: bool,
    #[serde(default = "default_tts_provider_browser")]
    pub tts_provider: String,
    #[serde(default)]
    pub realtime_bridge_available: bool,
    #[serde(default)]
    pub realtime_providers: Vec<String>,
    #[serde(default)]
    pub supported_tts_voices: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct SpeakRequest {
    pub text: String,
    #[serde(default)]
    pub voice: Option<String>,
    #[serde(default)]
    pub speed: Option<f32>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MissionVoiceBriefingItem {
    pub id: String,
    pub title: String,
    pub status: String,
    pub mode: String,
    pub owner_agent_id: String,
    pub step_count: usize,
    pub completed_step_count: usize,
    pub pending_approval_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingApprovalVoiceItem {
    pub id: String,
    pub tool_name: String,
    pub agent_id: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MissionVoiceBriefingResponse {
    pub spoken_summary: String,
    pub active_count: usize,
    pub waiting_approval_count: usize,
    pub paused_budget_count: usize,
    pub pending_approvals: Vec<PendingApprovalVoiceItem>,
    pub active_missions: Vec<MissionVoiceBriefingItem>,
}

#[derive(Debug, Deserialize)]
pub struct RealtimeVoiceToolCallRequest {
    pub tool: String,
    #[serde(default)]
    pub arguments: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RealtimeVoiceToolCallResponse {
    pub ok: bool,
    pub tool: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spoken_summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct RealtimeSessionRequest {
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub voice: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RealtimeSessionResponse {
    pub provider: String,
    pub transport: String,
    pub model: String,
    pub voice: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ws_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_ephemeral_token_or_ws_auth: Option<String>,
    pub instructions: String,
    pub tools: Vec<Value>,
}

#[derive(Debug, Deserialize)]
pub struct TranscribeRequest {
    pub audio_base64: String,
    #[serde(default = "default_audio_mime")]
    pub mime_type: String,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
}

fn default_audio_mime() -> String {
    "audio/webm".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TranscribeResponse {
    pub text: String,
    pub provider: String,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WhisperCliKind {
    WhisperCpp,
    PythonWhisper,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedWhisperCli {
    binary: PathBuf,
    kind: WhisperCliKind,
    model_path: Option<PathBuf>,
}

struct DecodedAudio {
    bytes: Vec<u8>,
    clean_base64: String,
    clean_mime: String,
    extension: &'static str,
}

#[derive(Debug, PartialEq, Eq)]
enum AudioDecodeError {
    BadRequest(String),
    PayloadTooLarge(String),
}

struct TempPathGuard {
    path: PathBuf,
    is_dir: bool,
}

impl TempPathGuard {
    fn file(path: PathBuf) -> Self {
        Self {
            path,
            is_dir: false,
        }
    }

    fn dir(path: PathBuf) -> Self {
        Self { path, is_dir: true }
    }
}

impl Drop for TempPathGuard {
    fn drop(&mut self) {
        if self.is_dir {
            let _ = std::fs::remove_dir_all(&self.path);
        } else {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub fn router() -> Router<Arc<AgentRuntime>> {
    Router::new()
        .route("/api/voice/status", get(voice_status))
        .route(
            "/api/voice/transcribe",
            post(transcribe_audio).layer(DefaultBodyLimit::max(MAX_TRANSCRIBE_BODY_BYTES)),
        )
        .route("/api/voice/speak", post(speak_text))
        .route("/api/voice/mission-briefing", get(mission_voice_briefing))
        .route("/api/voice/realtime/session", post(create_realtime_session))
        .route("/api/voice/realtime/tool-call", post(realtime_tool_call))
}

async fn voice_status(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    let status = compute_voice_status(&rt);
    Json(status)
}

fn non_empty_or<'a>(raw: &'a str, fallback: &'a str) -> &'a str {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        fallback
    } else {
        trimmed
    }
}

/// Resolves a voice secret checking `primary_env` first, then each fallback env var in order.
/// Returns `(resolved_env_name, secret_value)` on first configured non-placeholder match.
pub fn resolve_voice_secret(
    secrets: &SecretStore,
    primary_env: &str,
    fallback_envs: &[&str],
) -> Option<(String, String)> {
    let mut tried: Vec<&str> = Vec::with_capacity(1 + fallback_envs.len());
    for candidate in std::iter::once(primary_env).chain(fallback_envs.iter().copied()) {
        let trimmed = candidate.trim();
        if trimmed.is_empty() || tried.iter().any(|prev| prev.eq_ignore_ascii_case(trimmed)) {
            continue;
        }
        tried.push(trimmed);
        if let Some(val) = secrets.get_non_placeholder(trimmed) {
            return Some((trimmed.to_string(), val));
        }
    }
    None
}

pub fn is_local_voice_endpoint(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    let without_scheme = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))
        .unwrap_or(&lower);
    let authority = without_scheme.split('/').next().unwrap_or("");
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    matches!(host, "localhost" | "127.0.0.1" | "::1" | "0.0.0.0")
}

fn extract_azure_deployment_from_url(endpoint: &str) -> Option<String> {
    let base_part = endpoint.split(['?', '#']).next().unwrap_or(endpoint).trim();
    let lower = base_part.to_ascii_lowercase();
    let marker = "/openai/deployments/";
    let idx = lower.find(marker)?;
    let after = &base_part[idx + marker.len()..];
    let dep = after.split('/').next().unwrap_or("").trim();
    if dep.is_empty() {
        None
    } else {
        Some(dep.to_string())
    }
}

const DEFAULT_AZURE_VOICE_API_VERSION: &str = "2025-03-01-preview";

fn is_azure_v1_transcription_url(endpoint: &str) -> bool {
    let base_part = endpoint
        .split(['?', '#'])
        .next()
        .unwrap_or(endpoint)
        .trim()
        .trim_end_matches('/');
    base_part
        .to_ascii_lowercase()
        .ends_with("/openai/v1/audio/transcriptions")
}

fn query_has_api_version(query: &str) -> bool {
    query.split('&').any(|pair| {
        pair.split_once('=')
            .is_some_and(|(k, v)| k.trim().eq_ignore_ascii_case("api-version") && !v.trim().is_empty())
    })
}

fn resolve_azure_api_version<'a>(api_version: &'a str, effective_deployment: &str) -> &'a str {
    let trimmed = api_version.trim();
    if trimmed.is_empty() {
        return DEFAULT_AZURE_VOICE_API_VERSION;
    }
    if effective_deployment
        .to_ascii_lowercase()
        .contains("transcribe")
        && trimmed == "2024-06-01"
    {
        return DEFAULT_AZURE_VOICE_API_VERSION;
    }
    trimmed
}

fn find_path_start(url: &str) -> usize {
    if let Some(scheme_end) = url.find("://") {
        let after_scheme = scheme_end + 3;
        match url[after_scheme..].find('/') {
            Some(rel) => after_scheme + rel,
            None => url.len(),
        }
    } else {
        url.find('/').unwrap_or(url.len())
    }
}

fn find_segment_prefix_in_path(lower_path: &str, prefix: &str) -> Option<usize> {
    let mut search_from = 0;
    while let Some(rel) = lower_path[search_from..].find(prefix) {
        let idx = search_from + rel;
        let end = idx + prefix.len();
        if end == lower_path.len() || lower_path.as_bytes()[end] == b'/' {
            return Some(idx);
        }
        search_from = idx + 1;
    }
    None
}

fn normalize_azure_resource_root(base_part: &str) -> &str {
    let path_start = find_path_start(base_part);
    if path_start == base_part.len() {
        return base_part.trim_end_matches('/');
    }

    let lower_path = base_part[path_start..].to_ascii_lowercase();
    let earliest_cut = ["/api/projects", "/models", "/openai/deployments"]
        .into_iter()
        .filter_map(|prefix| find_segment_prefix_in_path(&lower_path, prefix))
        .min();

    let trimmed_prefix = match earliest_cut {
        Some(idx) => base_part[..path_start + idx].trim_end_matches('/'),
        None => base_part.trim_end_matches('/'),
    };

    let lower_rem = trimmed_prefix.to_ascii_lowercase();
    if lower_rem.ends_with("/openai/v1") {
        &trimmed_prefix[..trimmed_prefix.len() - "/openai/v1".len()]
    } else if lower_rem.ends_with("/openai") {
        &trimmed_prefix[..trimmed_prefix.len() - "/openai".len()]
    } else {
        trimmed_prefix
    }
    .trim_end_matches('/')
}

/// If `primary_url` targets an Azure AI Foundry `*.services.ai.azure.com` host, returns the
/// equivalent `*.cognitiveservices.azure.com` URL (preserving scheme, subdomain, port, path,
/// and query string). Returns `None` for any other host.
pub fn azure_foundry_fallback_url(primary_url: &str) -> Option<String> {
    const FOUNDRY_HOST_SUFFIX: &str = ".services.ai.azure.com";
    let trimmed = primary_url.trim();
    let scheme_end = trimmed.find("://")?;
    let scheme_prefix = &trimmed[..scheme_end + 3];
    let rest = &trimmed[scheme_end + 3..];

    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    let suffix = &rest[auth_end..];

    let (userinfo_prefix, host_port) = match authority.rfind('@') {
        Some(at) => (&authority[..at + 1], &authority[at + 1..]),
        None => ("", authority),
    };
    if host_port.starts_with('[') {
        return None;
    }
    let (host, port_suffix) = match host_port.split_once(':') {
        Some((h, _)) => (h, &host_port[h.len()..]),
        None => (host_port, ""),
    };

    let lower_host = host.to_ascii_lowercase();
    if !lower_host.ends_with(FOUNDRY_HOST_SUFFIX) || host.len() <= FOUNDRY_HOST_SUFFIX.len() {
        return None;
    }
    let subdomain = &host[..host.len() - FOUNDRY_HOST_SUFFIX.len()];
    if subdomain.is_empty() || subdomain.ends_with('.') {
        return None;
    }

    Some(format!(
        "{scheme_prefix}{userinfo_prefix}{subdomain}.cognitiveservices.azure.com{port_suffix}{suffix}"
    ))
}

fn format_azure_http_error(
    status: reqwest::StatusCode,
    attempted_url: &str,
    raw_text: &str,
) -> String {
    let safe_url = sanitize_error_text(attempted_url);
    let safe_body = sanitize_error_text(raw_text);
    if status == reqwest::StatusCode::NOT_FOUND {
        let hint = "check that Deployment Name matches Azure AI Foundry -> Models + endpoints, or paste the deployment's full Target URI";
        if safe_body.is_empty() {
            format!("Azure OpenAI STT API error ({status}) for {safe_url} — {hint}")
        } else {
            format!("Azure OpenAI STT API error ({status}) for {safe_url}: {safe_body} — {hint}")
        }
    } else if safe_body.is_empty() {
        format!("Azure OpenAI STT API error ({status}) for {safe_url}")
    } else {
        format!("Azure OpenAI STT API error ({status}) for {safe_url}: {safe_body}")
    }
}

/// Builds a normalized Azure OpenAI / Azure AI Foundry audio transcription URL.
///
/// Accepts:
/// - Resource or Foundry project base URL (e.g. `https://<resource>.openai.azure.com`,
///   `https://<resource>.services.ai.azure.com/api/projects/<project>`, or `.../models`) + deployment + api_version
/// - An explicit `/openai/v1/audio/transcriptions` URL (preserved verbatim)
/// - A full or partial `/openai/deployments/<dep>...` Target URI pasted directly into `azure_endpoint`
///   (normalized without doubling `/openai/deployments/...` or `/audio/transcriptions`).
pub fn build_azure_transcription_url(
    endpoint: &str,
    deployment: &str,
    api_version: &str,
) -> Result<String> {
    let raw_endpoint = endpoint.trim();
    if raw_endpoint.is_empty() {
        return Err(anyhow!(
            "missing Azure OpenAI endpoint — configure it in Settings -> Voice"
        ));
    }

    let endpoint_no_frag = raw_endpoint.split('#').next().unwrap_or(raw_endpoint).trim();
    let (base_part, query_part) = match endpoint_no_frag.split_once('?') {
        Some((b, q)) => (b.trim_end_matches('/'), Some(q.trim())),
        None => (endpoint_no_frag.trim_end_matches('/'), None),
    };
    let lower_base = base_part.to_ascii_lowercase();

    // Explicit OpenAI v1 audio transcriptions endpoint: preserve directly without rewriting.
    if lower_base.ends_with("/openai/v1/audio/transcriptions") {
        return Ok(match query_part {
            Some(q) if !q.is_empty() => format!("{base_part}?{q}"),
            _ => base_part.to_string(),
        });
    }

    let marker = "/openai/deployments/";
    if let Some(idx) = lower_base.find(marker) {
        let after = &base_part[idx + marker.len()..];
        let path_dep = after.split('/').next().unwrap_or("").trim();
        if !path_dep.is_empty() {
            let deployment_root = format!("{}{}", &base_part[..idx + marker.len()], path_dep);
            let url_path = format!("{deployment_root}/audio/transcriptions");
            let version = resolve_azure_api_version(api_version, path_dep);
            let url = match query_part {
                Some(q) if !q.is_empty() => {
                    if query_has_api_version(q) {
                        format!("{url_path}?{q}")
                    } else {
                        format!("{url_path}?{q}&api-version={version}")
                    }
                }
                _ => format!("{url_path}?api-version={version}"),
            };
            return Ok(url);
        }
    }

    let dep = deployment.trim().trim_matches('/');
    if dep.is_empty() {
        return Err(anyhow!(
            "missing Azure OpenAI deployment name — configure it in Settings -> Voice"
        ));
    }

    let version = resolve_azure_api_version(api_version, dep);
    let root = normalize_azure_resource_root(base_part);

    Ok(format!(
        "{root}/openai/deployments/{dep}/audio/transcriptions?api-version={version}"
    ))
}

/// Builds an OpenAI-compatible audio transcription URL without doubling `/audio/transcriptions`.
pub fn build_openai_transcription_url(base_url: &str) -> Result<String> {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(anyhow!(
            "missing OpenAI-compatible Voice base URL — configure it in Settings -> Voice"
        ));
    }
    if trimmed
        .to_ascii_lowercase()
        .ends_with("/audio/transcriptions")
    {
        Ok(trimmed.to_string())
    } else {
        Ok(format!("{trimmed}/audio/transcriptions"))
    }
}

pub(crate) fn is_azure_voice_key_configured(rt: &AgentRuntime, voice: &VoiceConfig) -> bool {
    let key_env = non_empty_or(&voice.azure_api_key_env, "VOICE_AZURE_OPENAI_API_KEY");
    rt.secrets.get_non_placeholder(key_env).is_some()
}

pub(crate) fn resolve_openai_voice_secret(
    rt: &AgentRuntime,
    voice: &VoiceConfig,
) -> Option<(String, String)> {
    let primary = non_empty_or(&voice.openai_api_key_env, "VOICE_OPENAI_API_KEY");
    resolve_voice_secret(&rt.secrets, primary, &[])
}

pub(crate) fn is_openai_voice_key_configured(rt: &AgentRuntime, voice: &VoiceConfig) -> bool {
    resolve_openai_voice_secret(rt, voice).is_some()
}

pub(crate) fn resolve_gemini_voice_secret(
    rt: &AgentRuntime,
    voice: &VoiceConfig,
) -> Option<(String, String)> {
    let primary = non_empty_or(&voice.gemini_api_key_env, "VOICE_GEMINI_API_KEY");
    resolve_voice_secret(&rt.secrets, primary, &[])
}

pub(crate) fn is_gemini_voice_key_configured(rt: &AgentRuntime, voice: &VoiceConfig) -> bool {
    resolve_gemini_voice_secret(rt, voice).is_some()
}

pub(crate) fn resolve_realtime_openai_secret(
    rt: &AgentRuntime,
    voice: &VoiceConfig,
) -> Option<(String, String)> {
    let primary = non_empty_or(&voice.openai_api_key_env, "VOICE_OPENAI_API_KEY");
    let fallback = non_empty_or(
        &rt.cfg.providers.openai_compat.api_key_env,
        "JARVIS_OPENAI_API_KEY",
    );
    resolve_voice_secret(&rt.secrets, primary, &[fallback])
}

pub(crate) fn resolve_realtime_gemini_secret(
    rt: &AgentRuntime,
    voice: &VoiceConfig,
) -> Option<(String, String)> {
    let primary = non_empty_or(&voice.gemini_api_key_env, "VOICE_GEMINI_API_KEY");
    let fallback = non_empty_or(&rt.cfg.providers.gemini.api_key_env, "GEMINI_API_KEY");
    resolve_voice_secret(&rt.secrets, primary, &[fallback])
}

fn detect_realtime_providers(rt: &AgentRuntime, voice: &VoiceConfig) -> Vec<String> {
    let mut providers = Vec::new();
    if resolve_realtime_openai_secret(rt, voice).is_some() {
        providers.push("openai".to_string());
    }
    if resolve_realtime_gemini_secret(rt, voice).is_some() {
        providers.push("gemini".to_string());
    }
    providers
}

pub(crate) fn is_custom_voice_key_configured(rt: &AgentRuntime, voice: &VoiceConfig) -> bool {
    let key_env = non_empty_or(&voice.custom_api_key_env, "VOICE_CUSTOM_API_KEY");
    rt.secrets.get_non_placeholder(key_env).is_some()
}

fn is_azure_openai_available(rt: &AgentRuntime, voice: &VoiceConfig) -> bool {
    let endpoint = voice.azure_endpoint.trim();
    if endpoint.is_empty() {
        return false;
    }
    let has_deployment = if is_azure_v1_transcription_url(endpoint) {
        !voice.azure_deployment.trim().is_empty()
    } else {
        !voice.azure_deployment.trim().is_empty()
            || extract_azure_deployment_from_url(endpoint).is_some()
    };
    has_deployment && is_azure_voice_key_configured(rt, voice)
}

fn is_custom_openai_available(rt: &AgentRuntime, voice: &VoiceConfig) -> bool {
    let base_url = voice.custom_base_url.trim();
    if base_url.is_empty() {
        return false;
    }
    let key_env = voice.custom_api_key_env.trim();
    is_local_voice_endpoint(base_url) || key_env.is_empty() || rt.secrets.is_configured(key_env)
}

pub(crate) fn compute_voice_status(rt: &AgentRuntime) -> VoiceStatusResponse {
    let voice_cfg = rt.voice_config();
    let azure_openai_available = is_azure_openai_available(rt, &voice_cfg);
    let local_whisper_available = resolve_local_whisper(&voice_cfg).is_some();
    let openai_stt_available = is_openai_voice_key_configured(rt, &voice_cfg);
    let gemini_stt_available = is_gemini_voice_key_configured(rt, &voice_cfg);
    let custom_openai_available = is_custom_openai_available(rt, &voice_cfg);

    let mut status = resolve_voice_status(
        &voice_cfg,
        azure_openai_available,
        local_whisper_available,
        openai_stt_available,
        gemini_stt_available,
        custom_openai_available,
    );
    status.realtime_providers = detect_realtime_providers(rt, &voice_cfg);
    status
}

fn resolve_voice_status(
    voice_cfg: &VoiceConfig,
    azure_openai_available: bool,
    local_whisper_available: bool,
    openai_stt_available: bool,
    gemini_stt_available: bool,
    custom_openai_available: bool,
) -> VoiceStatusResponse {
    // Auto priority order: azure_openai -> local_whisper -> openai -> gemini -> custom_openai
    let mut available_providers = Vec::new();
    if azure_openai_available {
        available_providers.push("azure_openai".to_string());
    }
    if local_whisper_available {
        available_providers.push("local_whisper".to_string());
    }
    if openai_stt_available {
        available_providers.push("openai".to_string());
    }
    if gemini_stt_available {
        available_providers.push("gemini".to_string());
    }
    if custom_openai_available {
        available_providers.push("custom_openai".to_string());
    }

    let configured = voice_cfg.stt_provider.trim().to_ascii_lowercase();
    let (active_provider, stt_available) = match configured.as_str() {
        "browser" => ("browser".to_string(), false),
        "azure_openai" => {
            if azure_openai_available {
                ("azure_openai".to_string(), true)
            } else {
                ("browser".to_string(), false)
            }
        }
        "local_whisper" => {
            if local_whisper_available {
                ("local_whisper".to_string(), true)
            } else {
                ("browser".to_string(), false)
            }
        }
        "openai" => {
            if openai_stt_available {
                ("openai".to_string(), true)
            } else {
                ("browser".to_string(), false)
            }
        }
        "gemini" => {
            if gemini_stt_available {
                ("gemini".to_string(), true)
            } else {
                ("browser".to_string(), false)
            }
        }
        "custom_openai" => {
            if custom_openai_available {
                ("custom_openai".to_string(), true)
            } else {
                ("browser".to_string(), false)
            }
        }
        _ => {
            if let Some(first) = available_providers.first() {
                (first.clone(), true)
            } else {
                ("browser".to_string(), false)
            }
        }
    };

    let (tts_provider, tts_available) = resolve_tts_provider(
        &configured,
        openai_stt_available,
        azure_openai_available,
        custom_openai_available,
    );
    let supported_tts_voices = if tts_available {
        SUPPORTED_NEURAL_TTS_VOICES
            .iter()
            .map(|v| (*v).to_string())
            .collect()
    } else {
        Vec::new()
    };

    let mut realtime_providers = Vec::new();
    if openai_stt_available {
        realtime_providers.push("openai".to_string());
    }
    if gemini_stt_available {
        realtime_providers.push("gemini".to_string());
    }

    VoiceStatusResponse {
        stt_available,
        active_provider,
        available_providers,
        azure_openai_available,
        openai_stt_available,
        gemini_stt_available,
        custom_openai_available,
        local_whisper_available,
        default_auto_send: voice_cfg.auto_send_after_dictation,
        default_auto_speak: voice_cfg.auto_speak_responses,
        silence_timeout_ms: voice_cfg.silence_timeout_ms,
        tts_available,
        tts_provider,
        realtime_bridge_available: true,
        realtime_providers,
        supported_tts_voices,
    }
}

fn resolve_tts_provider(
    configured_stt_provider: &str,
    openai_available: bool,
    azure_openai_available: bool,
    custom_openai_available: bool,
) -> (String, bool) {
    match configured_stt_provider {
        "azure_openai" if azure_openai_available => return ("azure_openai".to_string(), true),
        "custom_openai" if custom_openai_available => return ("custom_openai".to_string(), true),
        "openai" if openai_available => return ("openai".to_string(), true),
        _ => {}
    }

    if openai_available {
        ("openai".to_string(), true)
    } else if azure_openai_available {
        ("azure_openai".to_string(), true)
    } else if custom_openai_available {
        ("custom_openai".to_string(), true)
    } else {
        ("browser".to_string(), false)
    }
}

async fn transcribe_audio(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<TranscribeRequest>,
) -> impl IntoResponse {
    let started = Instant::now();

    let decoded = match decode_audio_payload(&req.audio_base64, &req.mime_type, MAX_AUDIO_BYTES) {
        Ok(d) => d,
        Err(AudioDecodeError::BadRequest(msg)) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))).into_response();
        }
        Err(AudioDecodeError::PayloadTooLarge(msg)) => {
            return (StatusCode::PAYLOAD_TOO_LARGE, Json(json!({ "error": msg }))).into_response();
        }
    };

    let voice_cfg = rt.voice_config();
    let language = sanitize_language_hint(req.language.as_deref());
    let requested = req
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&voice_cfg.stt_provider)
        .trim()
        .to_ascii_lowercase();

    let providers_to_try: Vec<&'static str> = match requested.as_str() {
        "auto" => {
            let mut list = Vec::new();
            if is_azure_openai_available(&rt, &voice_cfg) {
                list.push("azure_openai");
            }
            if resolve_local_whisper(&voice_cfg).is_some() {
                list.push("local_whisper");
            }
            if is_openai_voice_key_configured(&rt, &voice_cfg) {
                list.push("openai");
            }
            if is_gemini_voice_key_configured(&rt, &voice_cfg) {
                list.push("gemini");
            }
            if is_custom_openai_available(&rt, &voice_cfg) {
                list.push("custom_openai");
            }
            if list.is_empty() {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({
                        "error": "No backend STT provider is available (checked azure_openai, local_whisper, openai, gemini, custom_openai). Configure Azure OpenAI, Gemini, OpenAI, Custom Voice API, or Local Whisper in Settings -> Voice, or fall back to browser dictation."
                    })),
                )
                    .into_response();
            }
            list
        }
        "azure_openai" => vec!["azure_openai"],
        "local_whisper" => vec!["local_whisper"],
        "openai" => vec!["openai"],
        "gemini" => vec!["gemini"],
        "custom_openai" => vec!["custom_openai"],
        "browser" => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": "Voice STT provider is set to 'browser'; perform transcription in the browser speech recognition fallback."
                })),
            )
                .into_response();
        }
        other => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": format!("Unsupported STT provider `{other}` (expected auto, azure_openai, local_whisper, openai, gemini, or custom_openai)")
                })),
            )
                .into_response();
        }
    };

    let mut errors: Vec<String> = Vec::new();
    for provider in providers_to_try {
        let attempt = match provider {
            "azure_openai" => {
                transcribe_with_azure_openai(&rt, &decoded, language.as_deref()).await
            }
            "local_whisper" => {
                transcribe_with_local_whisper(&rt, &decoded, language.as_deref()).await
            }
            "openai" => transcribe_with_openai(&rt, &decoded, language.as_deref()).await,
            "gemini" => transcribe_with_gemini(&rt, &decoded, language.as_deref()).await,
            "custom_openai" => {
                transcribe_with_custom_openai(&rt, &decoded, language.as_deref()).await
            }
            _ => continue,
        };

        match attempt {
            Ok(text) => {
                let duration_ms = started.elapsed().as_millis() as u64;
                return (
                    StatusCode::OK,
                    Json(TranscribeResponse {
                        text,
                        provider: provider.to_string(),
                        duration_ms,
                    }),
                )
                    .into_response();
            }
            Err(err) => {
                let safe_err = sanitize_error_text(&err.to_string());
                warn!(provider = provider, error = %safe_err, "Voice STT backend failed");
                errors.push(format!("{provider}: {safe_err}"));
            }
        }
    }

    let combined = sanitize_error_text(&errors.join(" | "));
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({
            "error": format!("Speech transcription failed: {combined}")
        })),
    )
        .into_response()
}

fn decode_audio_payload(
    raw_base64: &str,
    raw_mime: &str,
    max_bytes: usize,
) -> std::result::Result<DecodedAudio, AudioDecodeError> {
    let trimmed = raw_base64.trim();
    if trimmed.is_empty() {
        return Err(AudioDecodeError::BadRequest(
            "audio_base64 must not be empty".to_string(),
        ));
    }

    let (data_url_mime, payload) = if let Some(rest) = trimmed.strip_prefix("data:") {
        if let Some((meta, data)) = rest.split_once(',') {
            let mime = meta.split(';').next().map(str::trim).filter(|s| !s.is_empty());
            (mime, data)
        } else {
            (None, trimmed)
        }
    } else {
        (None, trimmed)
    };

    let cleaned: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
    if cleaned.is_empty() {
        return Err(AudioDecodeError::BadRequest(
            "audio_base64 payload is empty".to_string(),
        ));
    }

    // Fast pre-check before allocating full decoded buffer.
    let max_encoded_len = (max_bytes / 3 + 2) * 4;
    if cleaned.len() > max_encoded_len {
        return Err(AudioDecodeError::PayloadTooLarge(format!(
            "audio payload exceeds maximum allowed size of {} bytes",
            max_bytes
        )));
    }

    let bytes = BASE64_STANDARD
        .decode(&cleaned)
        .or_else(|_| STANDARD_NO_PAD.decode(&cleaned))
        .map_err(|err| {
            AudioDecodeError::BadRequest(format!("invalid base64 audio payload: {err}"))
        })?;

    if bytes.is_empty() {
        return Err(AudioDecodeError::BadRequest(
            "decoded audio payload is empty".to_string(),
        ));
    }

    if bytes.len() > max_bytes {
        return Err(AudioDecodeError::PayloadTooLarge(format!(
            "decoded audio payload ({} bytes) exceeds maximum allowed size of {} bytes",
            bytes.len(),
            max_bytes
        )));
    }

    let effective_mime = if raw_mime.trim().is_empty() {
        data_url_mime.unwrap_or("audio/webm")
    } else {
        raw_mime
    };
    let clean_mime = normalize_mime_type(effective_mime);
    let extension = mime_to_extension(&clean_mime);

    Ok(DecodedAudio {
        bytes,
        clean_base64: cleaned,
        clean_mime,
        extension,
    })
}

pub fn normalize_mime_type(mime: &str) -> String {
    let base = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let sanitized: String = base
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '+' | '.'))
        .collect();
    if sanitized.contains('/') && !sanitized.starts_with('/') && !sanitized.ends_with('/') {
        sanitized
    } else {
        "audio/webm".to_string()
    }
}

pub fn mime_to_extension(mime: &str) -> &'static str {
    let base = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "audio/webm" | "video/webm" => "webm",
        "audio/ogg" | "application/ogg" | "audio/opus" => "ogg",
        "audio/wav" | "audio/x-wav" | "audio/wave" | "audio/vnd.wave" => "wav",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" | "video/mp4" => "m4a",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/aac" => "aac",
        "audio/amr" => "amr",
        _ => "webm",
    }
}

fn sanitize_language_hint(lang: Option<&str>) -> Option<String> {
    let raw = lang?.trim();
    if raw.is_empty() || raw.len() > 24 {
        return None;
    }
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .collect();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn iso_language_primary(lang: &str) -> String {
    lang.split(['-', '_'])
        .next()
        .unwrap_or(lang)
        .to_ascii_lowercase()
}

fn sanitize_error_text(raw: &str) -> String {
    let redacted = redact::redact_str(raw);
    let compact = redacted.trim();
    const MAX_LEN: usize = 600;
    if compact.chars().count() > MAX_LEN {
        let prefix: String = compact.chars().take(MAX_LEN).collect();
        format!("{prefix}...")
    } else {
        compact.to_string()
    }
}

fn classify_whisper_cli(binary: &Path) -> WhisperCliKind {
    let stem = binary
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if stem.contains("whisper-cli")
        || stem.contains("whisper_cli")
        || stem.contains("whisper-cpp")
        || stem.contains("whisper_cpp")
        || stem == "main"
    {
        WhisperCliKind::WhisperCpp
    } else {
        WhisperCliKind::PythonWhisper
    }
}

fn find_executable_on_path(cmd: &str) -> Option<PathBuf> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return None;
    }

    let as_path = Path::new(trimmed);
    if as_path.components().count() > 1 {
        return as_path.is_file().then(|| as_path.to_path_buf());
    }

    let path_var = std::env::var_os("PATH")?;
    let has_ext = as_path.extension().is_some();

    #[cfg(windows)]
    let exts: Vec<String> = if has_ext {
        vec![String::new()]
    } else {
        std::env::var("PATHEXT")
            .ok()
            .map(|v| {
                v.split(';')
                    .map(|e| e.trim().to_ascii_lowercase())
                    .filter(|e| !e.is_empty())
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| {
                vec![
                    ".exe".to_string(),
                    ".cmd".to_string(),
                    ".bat".to_string(),
                    String::new(),
                ]
            })
    };

    #[cfg(not(windows))]
    let exts: Vec<String> = {
        let _ = has_ext;
        vec![String::new()]
    };

    for dir in std::env::split_paths(&path_var) {
        for ext in &exts {
            let candidate = if ext.is_empty() {
                dir.join(trimmed)
            } else {
                dir.join(format!("{trimmed}{ext}"))
            };
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn resolve_local_whisper(cfg: &VoiceConfig) -> Option<ResolvedWhisperCli> {
    let model_path = cfg
        .whisper_model_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let model_file_exists = model_path.as_deref().is_some_and(Path::is_file);

    if let Some(configured_cli) = cfg
        .whisper_cli_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let bin = find_executable_on_path(configured_cli)?;
        let kind = classify_whisper_cli(&bin);
        if kind == WhisperCliKind::WhisperCpp && !model_file_exists {
            return None;
        }
        return Some(ResolvedWhisperCli {
            binary: bin,
            kind,
            model_path,
        });
    }

    // Auto-discover on PATH: prefer whisper-cli (if a valid model file is configured), then whisper / faster-whisper.
    if model_file_exists {
        if let Some(bin) = find_executable_on_path("whisper-cli") {
            return Some(ResolvedWhisperCli {
                binary: bin,
                kind: WhisperCliKind::WhisperCpp,
                model_path,
            });
        }
    }

    for candidate in ["whisper", "faster-whisper"] {
        if let Some(bin) = find_executable_on_path(candidate) {
            return Some(ResolvedWhisperCli {
                binary: bin,
                kind: WhisperCliKind::PythonWhisper,
                model_path,
            });
        }
    }

    None
}

async fn transcribe_with_local_whisper(
    rt: &AgentRuntime,
    audio: &DecodedAudio,
    language: Option<&str>,
) -> Result<String> {
    let voice_cfg = rt.voice_config();
    let resolved = resolve_local_whisper(&voice_cfg).ok_or_else(|| {
        anyhow!(
            "local_whisper is not available (configure voice.whisper_cli_path / voice.whisper_model_path or install whisper-cli / whisper on PATH)"
        )
    })?;

    let token = Uuid::new_v4().simple().to_string();
    let audio_path = std::env::temp_dir().join(format!("jarvis_voice_{token}.{}", audio.extension));
    tokio::fs::write(&audio_path, &audio.bytes)
        .await
        .with_context(|| format!("failed to write temporary audio file {}", audio_path.display()))?;
    let _audio_guard = TempPathGuard::file(audio_path.clone());

    let mut cmd = Command::new(&resolved.binary);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    if rt.secrets.scrub_subprocess_env() {
        for (key, _) in std::env::vars_os() {
            let key_str = key.to_string_lossy();
            if rt.secrets.is_managed_secret_key(&key_str) || redact::is_sensitive_key(&key_str) {
                cmd.env_remove(&key);
            }
        }
    }

    let mut out_dir_guard: Option<TempPathGuard> = None;
    let mut expected_txt_path: Option<PathBuf> = None;

    match resolved.kind {
        WhisperCliKind::WhisperCpp => {
            let model = resolved.model_path.as_ref().ok_or_else(|| {
                anyhow!("whisper-cli requires voice.whisper_model_path pointing to a .bin ggml model")
            })?;
            cmd.arg("-m")
                .arg(model)
                .arg("-f")
                .arg(&audio_path)
                .arg("-nt");
            if let Some(lang) = language {
                cmd.arg("-l").arg(iso_language_primary(lang));
            }
        }
        WhisperCliKind::PythonWhisper => {
            let out_dir = std::env::temp_dir().join(format!("jarvis_voice_out_{token}"));
            tokio::fs::create_dir_all(&out_dir).await.with_context(|| {
                format!(
                    "failed to create temporary whisper output directory {}",
                    out_dir.display()
                )
            })?;
            let stem = audio_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("audio");
            expected_txt_path = Some(out_dir.join(format!("{stem}.txt")));
            cmd.arg(&audio_path)
                .arg("--output_format")
                .arg("txt")
                .arg("--output_dir")
                .arg(&out_dir);
            if let Some(ref model) = resolved.model_path {
                cmd.arg("--model").arg(model);
            }
            if let Some(lang) = language {
                cmd.arg("--language").arg(iso_language_primary(lang));
            }
            out_dir_guard = Some(TempPathGuard::dir(out_dir));
        }
    }

    let output = tokio::time::timeout(
        Duration::from_secs(STT_REQUEST_TIMEOUT_SECS),
        cmd.output(),
    )
    .await
    .map_err(|_| anyhow!("local whisper timed out after {STT_REQUEST_TIMEOUT_SECS}s"))?
    .with_context(|| format!("failed to execute {}", resolved.binary.display()))?;

    let _keep_dir_alive = out_dir_guard;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let safe_stderr = sanitize_error_text(&stderr);
        return Err(anyhow!(
            "local whisper exited with status {}: {safe_stderr}",
            output.status
        ));
    }

    let raw_transcript = if let Some(ref txt_path) = expected_txt_path {
        if txt_path.is_file() {
            tokio::fs::read_to_string(txt_path).await.unwrap_or_default()
        } else {
            String::from_utf8_lossy(&output.stdout).to_string()
        }
    } else {
        String::from_utf8_lossy(&output.stdout).to_string()
    };

    let transcript = clean_whisper_transcript(&raw_transcript);
    Ok(transcript)
}

fn clean_whisper_transcript(raw: &str) -> String {
    let lines: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.eq_ignore_ascii_case("[BLANK_AUDIO]"))
        .collect();
    lines.join(" ").trim().to_string()
}

/// Pure-Rust RFC 2046 `multipart/form-data` builder for OpenAI `/audio/transcriptions`
/// (avoids enabling `reqwest`'s optional `multipart` feature).
pub fn build_openai_multipart_body(
    boundary: &str,
    audio_bytes: &[u8],
    mime_type: &str,
    extension: &str,
    model: &str,
    language: Option<&str>,
) -> Vec<u8> {
    let safe_mime = normalize_mime_type(mime_type);
    let safe_ext: String = extension
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let safe_ext = if safe_ext.is_empty() {
        "webm".to_string()
    } else {
        safe_ext
    };
    let safe_model = model.replace(['\r', '\n'], "").trim().to_string();

    let mut body = Vec::with_capacity(audio_bytes.len() + 512);

    // 1. file field
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"file\"; filename=\"audio.{safe_ext}\"\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(format!("Content-Type: {safe_mime}\r\n\r\n").as_bytes());
    body.extend_from_slice(audio_bytes);
    body.extend_from_slice(b"\r\n");

    // 2. model field
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(b"Content-Disposition: form-data; name=\"model\"\r\n\r\n");
    body.extend_from_slice(safe_model.as_bytes());
    body.extend_from_slice(b"\r\n");

    // 3. response_format field
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(b"Content-Disposition: form-data; name=\"response_format\"\r\n\r\n");
    body.extend_from_slice(b"json\r\n");

    // 4. optional language field
    if let Some(lang) = language.and_then(|l| sanitize_language_hint(Some(l))) {
        let iso = iso_language_primary(&lang);
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(b"Content-Disposition: form-data; name=\"language\"\r\n\r\n");
        body.extend_from_slice(iso.as_bytes());
        body.extend_from_slice(b"\r\n");
    }

    // Closing boundary
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    body
}

async fn transcribe_with_azure_openai(
    rt: &AgentRuntime,
    audio: &DecodedAudio,
    language: Option<&str>,
) -> Result<String> {
    let voice_cfg = rt.voice_config();
    let endpoint = build_azure_transcription_url(
        &voice_cfg.azure_endpoint,
        &voice_cfg.azure_deployment,
        &voice_cfg.azure_api_version,
    )?;

    let key_env = non_empty_or(&voice_cfg.azure_api_key_env, "VOICE_AZURE_OPENAI_API_KEY");
    let api_key = rt.secrets.get_non_placeholder(key_env).ok_or_else(|| {
        anyhow!(
            "missing Azure OpenAI Voice API key `{key_env}` — configure it in Settings -> Voice or Settings -> Secrets"
        )
    })?;

    let deployment_model = extract_azure_deployment_from_url(&voice_cfg.azure_endpoint)
        .or_else(|| {
            let dep = voice_cfg.azure_deployment.trim();
            (!dep.is_empty()).then(|| dep.to_string())
        })
        .unwrap_or_else(|| "whisper-1".to_string());

    let boundary = format!("----JarvisVoiceBoundary{}", Uuid::new_v4().simple());
    let body = build_openai_multipart_body(
        &boundary,
        &audio.bytes,
        &audio.clean_mime,
        audio.extension,
        &deployment_model,
        language,
    );
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let fallback_url = azure_foundry_fallback_url(&endpoint);
    let retry_body = fallback_url.as_ref().map(|_| body.clone());

    let client = Client::builder()
        .timeout(Duration::from_secs(STT_REQUEST_TIMEOUT_SECS))
        .build()
        .context("failed to build HTTP client for Azure OpenAI STT")?;

    let mut attempted_url = endpoint.clone();
    let resp = client
        .post(&attempted_url)
        .header("api-key", api_key.trim())
        .header(reqwest::header::CONTENT_TYPE, &content_type)
        .body(body)
        .send()
        .await
        .map_err(|err| {
            anyhow!(
                "Azure OpenAI STT request failed ({}): {}",
                sanitize_error_text(&attempted_url),
                sanitize_error_text(&err.to_string())
            )
        })?;

    let mut status = resp.status();
    let mut raw_text = resp.text().await.unwrap_or_default();

    if status == reqwest::StatusCode::NOT_FOUND {
        if let (Some(fb_url), Some(fb_body)) = (fallback_url, retry_body) {
            warn!(
                primary_url = %sanitize_error_text(&attempted_url),
                fallback_url = %sanitize_error_text(&fb_url),
                "Azure AI Foundry endpoint returned 404; retrying via cognitiveservices.azure.com"
            );
            attempted_url = fb_url;
            let fb_resp = client
                .post(&attempted_url)
                .header("api-key", api_key.trim())
                .header(reqwest::header::CONTENT_TYPE, &content_type)
                .body(fb_body)
                .send()
                .await
                .map_err(|err| {
                    anyhow!(
                        "Azure OpenAI STT request failed ({}): {}",
                        sanitize_error_text(&attempted_url),
                        sanitize_error_text(&err.to_string())
                    )
                })?;
            status = fb_resp.status();
            raw_text = fb_resp.text().await.unwrap_or_default();
        }
    }

    if !status.is_success() {
        return Err(anyhow!(format_azure_http_error(
            status,
            &attempted_url,
            &raw_text
        )));
    }

    if let Ok(parsed) = serde_json::from_str::<Value>(&raw_text) {
        if let Some(text) = parsed.get("text").and_then(|v| v.as_str()) {
            return Ok(text.trim().to_string());
        }
    }

    Ok(raw_text.trim().to_string())
}

async fn transcribe_with_custom_openai(
    rt: &AgentRuntime,
    audio: &DecodedAudio,
    language: Option<&str>,
) -> Result<String> {
    let voice_cfg = rt.voice_config();
    let endpoint = build_openai_transcription_url(&voice_cfg.custom_base_url)?;

    let key_env = voice_cfg.custom_api_key_env.trim();
    let api_key = if key_env.is_empty() {
        None
    } else {
        rt.secrets.get_non_placeholder(key_env)
    };

    let model = non_empty_or(&voice_cfg.custom_stt_model, "whisper-1");

    let boundary = format!("----JarvisVoiceBoundary{}", Uuid::new_v4().simple());
    let body = build_openai_multipart_body(
        &boundary,
        &audio.bytes,
        &audio.clean_mime,
        audio.extension,
        model,
        language,
    );

    let client = Client::builder()
        .timeout(Duration::from_secs(STT_REQUEST_TIMEOUT_SECS))
        .build()
        .context("failed to build HTTP client for Custom OpenAI-Compatible STT")?;

    let mut req_builder = client.post(&endpoint).header(
        reqwest::header::CONTENT_TYPE,
        format!("multipart/form-data; boundary={boundary}"),
    );
    if let Some(ref key) = api_key {
        req_builder = req_builder.header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", key.trim()),
        );
    }

    let resp = req_builder.body(body).send().await.map_err(|err| {
        anyhow!(
            "Custom Voice STT request failed: {}",
            sanitize_error_text(&err.to_string())
        )
    })?;

    let status = resp.status();
    let raw_text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(anyhow!(
            "Custom Voice STT API error ({status}): {}",
            sanitize_error_text(&raw_text)
        ));
    }

    if let Ok(parsed) = serde_json::from_str::<Value>(&raw_text) {
        if let Some(text) = parsed.get("text").and_then(|v| v.as_str()) {
            return Ok(text.trim().to_string());
        }
    }

    Ok(raw_text.trim().to_string())
}

async fn transcribe_with_openai(
    rt: &AgentRuntime,
    audio: &DecodedAudio,
    language: Option<&str>,
) -> Result<String> {
    let voice_cfg = rt.voice_config();
    let primary_env = non_empty_or(&voice_cfg.openai_api_key_env, "VOICE_OPENAI_API_KEY");
    let (_, api_key) = resolve_openai_voice_secret(rt, &voice_cfg).ok_or_else(|| {
        anyhow!(
            "missing OpenAI Voice API key `{primary_env}` — configure it in Settings -> Voice or Settings -> Secrets"
        )
    })?;

    let model = non_empty_or(&voice_cfg.openai_stt_model, "whisper-1");

    let boundary = format!("----JarvisVoiceBoundary{}", Uuid::new_v4().simple());
    let body = build_openai_multipart_body(
        &boundary,
        &audio.bytes,
        &audio.clean_mime,
        audio.extension,
        model,
        language,
    );

    let base_url = non_empty_or(&voice_cfg.openai_base_url, "https://api.openai.com/v1");
    let endpoint = build_openai_transcription_url(base_url)?;

    let client = Client::builder()
        .timeout(Duration::from_secs(STT_REQUEST_TIMEOUT_SECS))
        .build()
        .context("failed to build HTTP client for OpenAI STT")?;

    let resp = client
        .post(&endpoint)
        .header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", api_key.trim()),
        )
        .header(
            reqwest::header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
        .map_err(|err| anyhow!("OpenAI STT request failed: {}", sanitize_error_text(&err.to_string())))?;

    let status = resp.status();
    let raw_text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(anyhow!(
            "OpenAI STT API error ({status}): {}",
            sanitize_error_text(&raw_text)
        ));
    }

    if let Ok(parsed) = serde_json::from_str::<Value>(&raw_text) {
        if let Some(text) = parsed.get("text").and_then(|v| v.as_str()) {
            return Ok(text.trim().to_string());
        }
    }

    Ok(raw_text.trim().to_string())
}

async fn transcribe_with_gemini(
    rt: &AgentRuntime,
    audio: &DecodedAudio,
    language: Option<&str>,
) -> Result<String> {
    let voice_cfg = rt.voice_config();
    let primary_env = non_empty_or(&voice_cfg.gemini_api_key_env, "VOICE_GEMINI_API_KEY");
    let (_, api_key) = resolve_gemini_voice_secret(rt, &voice_cfg).ok_or_else(|| {
        anyhow!(
            "missing Gemini Voice API key `{primary_env}` — configure it in Settings -> Voice or Settings -> Secrets"
        )
    })?;

    let model = non_empty_or(&voice_cfg.gemini_stt_model, "gemini-2.5-flash");
    let base_url = non_empty_or(
        &voice_cfg.gemini_base_url,
        "https://generativelanguage.googleapis.com/v1beta",
    );

    let endpoint = format!(
        "{}/models/{}:generateContent",
        base_url.trim_end_matches('/'),
        model
    );

    let prompt = match language {
        Some(lang) if !lang.is_empty() => {
            format!("{GEMINI_TRANSCRIBE_PROMPT} Language hint: {lang}.")
        }
        _ => GEMINI_TRANSCRIBE_PROMPT.to_string(),
    };

    let body = json!({
        "contents": [{
            "role": "user",
            "parts": [
                { "text": prompt },
                {
                    "inlineData": {
                        "mimeType": audio.clean_mime,
                        "data": audio.clean_base64
                    }
                }
            ]
        }],
        "generationConfig": {
            "temperature": 0.0
        }
    });

    let client = Client::builder()
        .timeout(Duration::from_secs(STT_REQUEST_TIMEOUT_SECS))
        .build()
        .context("failed to build HTTP client for Gemini STT")?;

    let resp = client
        .post(&endpoint)
        .header("x-goog-api-key", api_key.trim())
        .json(&body)
        .send()
        .await
        .map_err(|err| anyhow!("Gemini STT request failed: {}", sanitize_error_text(&err.to_string())))?;

    let status = resp.status();
    let raw_text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(anyhow!(
            "Gemini STT API error ({status}): {}",
            sanitize_error_text(&raw_text)
        ));
    }

    let parsed: Value = serde_json::from_str(&raw_text)
        .context("failed to parse Gemini STT JSON response")?;

    let parts = parsed
        .pointer("/candidates/0/content/parts")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut chunks = Vec::new();
    for part in parts {
        if let Some(txt) = part.get("text").and_then(|v| v.as_str()) {
            let trimmed = txt.trim();
            if !trimmed.is_empty() {
                chunks.push(trimmed.to_string());
            }
        }
    }

    Ok(chunks.join(" ").trim().to_string())
}

// ---------------------------------------------------------------------------
// Phase 5: Neural / Chunked TTS (`POST /api/voice/speak`)
// ---------------------------------------------------------------------------

/// Sanitizes and redacts text for TTS synthesis, enforcing `MAX_TTS_TEXT_CHARS`.
pub fn sanitize_tts_text(raw: &str) -> std::result::Result<String, String> {
    let redacted = redact::redact_str(raw);
    let trimmed = redacted.trim();
    if trimmed.is_empty() {
        return Err("text must not be empty".to_string());
    }
    let clamped: String = trimmed.chars().take(MAX_TTS_TEXT_CHARS).collect();
    let final_text = clamped.trim();
    if final_text.is_empty() {
        return Err("text must not be empty".to_string());
    }
    Ok(final_text.to_string())
}

fn sanitize_tts_voice(raw: Option<&str>) -> String {
    let Some(v) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return DEFAULT_TTS_VOICE.to_string();
    };
    let clean: String = v
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(48)
        .collect();
    if clean.is_empty() {
        DEFAULT_TTS_VOICE.to_string()
    } else {
        clean
    }
}

fn clamp_tts_speed(speed: Option<f32>) -> f32 {
    match speed {
        Some(v) if v.is_finite() => v.clamp(0.25, 4.0),
        _ => 1.0,
    }
}

/// Builds an OpenAI-compatible `/audio/speech` URL without doubling segments.
pub fn build_openai_speech_url(base_url: &str) -> Result<String> {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(anyhow!(
            "missing OpenAI-compatible Voice base URL — configure it in Settings -> Voice"
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with("/audio/speech") {
        Ok(trimmed.to_string())
    } else if lower.ends_with("/audio/transcriptions") {
        let prefix = &trimmed[..trimmed.len() - "/audio/transcriptions".len()];
        Ok(format!("{prefix}/audio/speech"))
    } else {
        Ok(format!("{trimmed}/audio/speech"))
    }
}

/// Builds an Azure OpenAI / Azure AI Foundry `/audio/speech` URL.
pub fn build_azure_speech_url(
    endpoint: &str,
    deployment: &str,
    api_version: &str,
) -> Result<String> {
    let raw_endpoint = endpoint.trim();
    if raw_endpoint.is_empty() {
        return Err(anyhow!(
            "missing Azure OpenAI endpoint — configure it in Settings -> Voice"
        ));
    }

    let endpoint_no_frag = raw_endpoint.split('#').next().unwrap_or(raw_endpoint).trim();
    let (base_part, query_part) = match endpoint_no_frag.split_once('?') {
        Some((b, q)) => (b.trim_end_matches('/'), Some(q.trim())),
        None => (endpoint_no_frag.trim_end_matches('/'), None),
    };
    let lower_base = base_part.to_ascii_lowercase();

    if lower_base.ends_with("/openai/v1/audio/speech") {
        return Ok(match query_part {
            Some(q) if !q.is_empty() => format!("{base_part}?{q}"),
            _ => base_part.to_string(),
        });
    }
    if lower_base.ends_with("/openai/v1/audio/transcriptions") {
        let prefix = &base_part[..base_part.len() - "/audio/transcriptions".len()];
        let url_path = format!("{prefix}/audio/speech");
        return Ok(match query_part {
            Some(q) if !q.is_empty() => format!("{url_path}?{q}"),
            _ => url_path,
        });
    }

    let dep = deployment
        .trim()
        .trim_matches('/')
        .to_string();
    let effective_dep = if dep.is_empty() {
        extract_azure_deployment_from_url(base_part).unwrap_or_else(|| "tts".to_string())
    } else {
        dep
    };
    let version = resolve_azure_api_version(api_version, &effective_dep);
    let root = normalize_azure_resource_root(base_part);
    Ok(format!(
        "{root}/openai/deployments/{effective_dep}/audio/speech?api-version={version}"
    ))
}

async fn speak_text(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<SpeakRequest>,
) -> impl IntoResponse {
    let clean_text = match sanitize_tts_text(&req.text) {
        Ok(t) => t,
        Err(msg) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": msg, "fallback": "browser" })),
            )
                .into_response();
        }
    };

    let voice = sanitize_tts_voice(req.voice.as_deref());
    let speed = clamp_tts_speed(req.speed);
    let model_override = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let voice_cfg = rt.voice_config();
    let openai_avail = is_openai_voice_key_configured(&rt, &voice_cfg);
    let azure_avail = is_azure_openai_available(&rt, &voice_cfg);
    let custom_avail = is_custom_openai_available(&rt, &voice_cfg);

    let requested = req
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("auto")
        .to_ascii_lowercase();

    let providers_to_try: Vec<&'static str> = match requested.as_str() {
        "auto" => {
            let mut list = Vec::new();
            let configured = voice_cfg.stt_provider.trim().to_ascii_lowercase();
            let preferred = match configured.as_str() {
                "azure_openai" if azure_avail => Some("azure_openai"),
                "custom_openai" if custom_avail => Some("custom_openai"),
                "openai" if openai_avail => Some("openai"),
                _ => None,
            };
            if let Some(p) = preferred {
                list.push(p);
            }
            for (cand, avail) in [
                ("openai", openai_avail),
                ("azure_openai", azure_avail),
                ("custom_openai", custom_avail),
            ] {
                if avail && !list.contains(&cand) {
                    list.push(cand);
                }
            }
            if list.is_empty() {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({
                        "error": "No cloud neural TTS provider is configured (checked VOICE_OPENAI_API_KEY, VOICE_AZURE_OPENAI_API_KEY, and Custom Voice API). Falling back to browser speech synthesis.",
                        "fallback": "browser"
                    })),
                )
                    .into_response();
            }
            list
        }
        "openai" => {
            if !openai_avail {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({
                        "error": "OpenAI Voice API key is not configured for neural TTS.",
                        "fallback": "browser"
                    })),
                )
                    .into_response();
            }
            vec!["openai"]
        }
        "azure_openai" => {
            if !azure_avail {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({
                        "error": "Azure OpenAI Voice endpoint/key is not configured for neural TTS.",
                        "fallback": "browser"
                    })),
                )
                    .into_response();
            }
            vec!["azure_openai"]
        }
        "custom_openai" => {
            if !custom_avail {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({
                        "error": "Custom OpenAI-compatible Voice API is not configured for neural TTS.",
                        "fallback": "browser"
                    })),
                )
                    .into_response();
            }
            vec!["custom_openai"]
        }
        "browser" => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": "Provider 'browser' uses local browser Web Speech API directly.",
                    "fallback": "browser"
                })),
            )
                .into_response();
        }
        other => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": format!("Unsupported TTS provider `{other}` (expected auto, openai, azure_openai, or custom_openai)"),
                    "fallback": "browser"
                })),
            )
                .into_response();
        }
    };

    let mut errors: Vec<String> = Vec::new();
    for provider in providers_to_try {
        let attempt = match provider {
            "openai" => {
                synthesize_with_openai(&rt, &clean_text, &voice, speed, model_override.as_deref())
                    .await
            }
            "azure_openai" => {
                synthesize_with_azure_openai(
                    &rt,
                    &clean_text,
                    &voice,
                    speed,
                    model_override.as_deref(),
                )
                .await
            }
            "custom_openai" => {
                synthesize_with_custom_openai(
                    &rt,
                    &clean_text,
                    &voice,
                    speed,
                    model_override.as_deref(),
                )
                .await
            }
            _ => continue,
        };

        match attempt {
            Ok(audio_bytes) => {
                let mut headers = axum::http::HeaderMap::new();
                headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/mpeg"));
                headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                if let Ok(val) = HeaderValue::from_str(provider) {
                    headers.insert(HeaderName::from_static("x-jarvis-tts-provider"), val);
                }
                return (StatusCode::OK, headers, audio_bytes).into_response();
            }
            Err(err) => {
                let safe_err = sanitize_error_text(&err.to_string());
                warn!(provider = provider, error = %safe_err, "Voice neural TTS backend failed");
                errors.push(format!("{provider}: {safe_err}"));
            }
        }
    }

    let combined = sanitize_error_text(&errors.join(" | "));
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({
            "error": format!("Neural speech synthesis failed: {combined}"),
            "fallback": "browser"
        })),
    )
        .into_response()
}

async fn synthesize_with_openai(
    rt: &AgentRuntime,
    text: &str,
    voice: &str,
    speed: f32,
    model_override: Option<&str>,
) -> Result<Vec<u8>> {
    let voice_cfg = rt.voice_config();
    let primary_env = non_empty_or(&voice_cfg.openai_api_key_env, "VOICE_OPENAI_API_KEY");
    let (_, api_key) = resolve_openai_voice_secret(rt, &voice_cfg).ok_or_else(|| {
        anyhow!(
            "missing OpenAI Voice API key `{primary_env}` — configure it in Settings -> Voice or Settings -> Secrets"
        )
    })?;

    let base_url = non_empty_or(&voice_cfg.openai_base_url, "https://api.openai.com/v1");
    let endpoint = build_openai_speech_url(base_url)?;
    let primary_model = model_override.unwrap_or(DEFAULT_OPENAI_TTS_MODEL);

    let client = Client::builder()
        .timeout(Duration::from_secs(TTS_REQUEST_TIMEOUT_SECS))
        .build()
        .context("failed to build HTTP client for OpenAI TTS")?;

    let payload = json!({
        "model": primary_model,
        "input": text,
        "voice": voice,
        "response_format": "mp3",
        "speed": speed,
    });

    let resp = client
        .post(&endpoint)
        .header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", api_key.trim()),
        )
        .json(&payload)
        .send()
        .await
        .map_err(|err| {
            anyhow!(
                "OpenAI TTS request failed: {}",
                sanitize_error_text(&err.to_string())
            )
        })?;

    let mut status = resp.status();
    if status.is_success() {
        let bytes = resp.bytes().await.context("failed to read OpenAI TTS audio")?;
        if bytes.is_empty() {
            return Err(anyhow!("OpenAI TTS returned empty audio"));
        }
        return Ok(bytes.to_vec());
    }

    let mut raw_err = resp.text().await.unwrap_or_default();

    // Graceful downgrade to `tts-1` if account/gateway does not yet enable `gpt-4o-mini-tts`.
    if model_override.is_none()
        && primary_model == DEFAULT_OPENAI_TTS_MODEL
        && matches!(
            status,
            reqwest::StatusCode::BAD_REQUEST | reqwest::StatusCode::NOT_FOUND
        )
    {
        let fallback_payload = json!({
            "model": FALLBACK_OPENAI_TTS_MODEL,
            "input": text,
            "voice": voice,
            "response_format": "mp3",
            "speed": speed,
        });
        let fb_resp = client
            .post(&endpoint)
            .header(
                reqwest::header::AUTHORIZATION,
                format!("Bearer {}", api_key.trim()),
            )
            .json(&fallback_payload)
            .send()
            .await
            .map_err(|err| {
                anyhow!(
                    "OpenAI TTS fallback request failed: {}",
                    sanitize_error_text(&err.to_string())
                )
            })?;
        status = fb_resp.status();
        if status.is_success() {
            let bytes = fb_resp
                .bytes()
                .await
                .context("failed to read OpenAI TTS fallback audio")?;
            if bytes.is_empty() {
                return Err(anyhow!("OpenAI TTS fallback returned empty audio"));
            }
            return Ok(bytes.to_vec());
        }
        raw_err = fb_resp.text().await.unwrap_or_default();
    }

    Err(anyhow!(
        "OpenAI TTS API error ({status}): {}",
        sanitize_error_text(&raw_err)
    ))
}

async fn synthesize_with_azure_openai(
    rt: &AgentRuntime,
    text: &str,
    voice: &str,
    speed: f32,
    model_override: Option<&str>,
) -> Result<Vec<u8>> {
    let voice_cfg = rt.voice_config();
    let key_env = non_empty_or(&voice_cfg.azure_api_key_env, "VOICE_AZURE_OPENAI_API_KEY");
    let api_key = rt.secrets.get_non_placeholder(key_env).ok_or_else(|| {
        anyhow!(
            "missing Azure OpenAI Voice API key `{key_env}` — configure it in Settings -> Voice or Settings -> Secrets"
        )
    })?;

    let tts_deployment = model_override
        .map(str::to_string)
        .or_else(|| rt.secrets.get_non_placeholder("VOICE_AZURE_TTS_DEPLOYMENT"))
        .or_else(|| {
            let dep = voice_cfg.azure_deployment.trim();
            (!dep.is_empty()).then(|| dep.to_string())
        })
        .unwrap_or_else(|| "tts".to_string());

    let endpoint = build_azure_speech_url(
        &voice_cfg.azure_endpoint,
        &tts_deployment,
        &voice_cfg.azure_api_version,
    )?;
    let fallback_url = azure_foundry_fallback_url(&endpoint);

    let payload = json!({
        "model": tts_deployment,
        "input": text,
        "voice": voice,
        "response_format": "mp3",
        "speed": speed,
    });

    let client = Client::builder()
        .timeout(Duration::from_secs(TTS_REQUEST_TIMEOUT_SECS))
        .build()
        .context("failed to build HTTP client for Azure OpenAI TTS")?;

    let mut attempted_url = endpoint.clone();
    let resp = client
        .post(&attempted_url)
        .header("api-key", api_key.trim())
        .json(&payload)
        .send()
        .await
        .map_err(|err| {
            anyhow!(
                "Azure OpenAI TTS request failed ({}): {}",
                sanitize_error_text(&attempted_url),
                sanitize_error_text(&err.to_string())
            )
        })?;

    let mut status = resp.status();
    if status.is_success() {
        let bytes = resp
            .bytes()
            .await
            .context("failed to read Azure OpenAI TTS audio")?;
        if bytes.is_empty() {
            return Err(anyhow!("Azure OpenAI TTS returned empty audio"));
        }
        return Ok(bytes.to_vec());
    }

    let mut raw_err = resp.text().await.unwrap_or_default();
    if status == reqwest::StatusCode::NOT_FOUND {
        if let Some(fb_url) = fallback_url {
            attempted_url = fb_url;
            let fb_resp = client
                .post(&attempted_url)
                .header("api-key", api_key.trim())
                .json(&payload)
                .send()
                .await
                .map_err(|err| {
                    anyhow!(
                        "Azure OpenAI TTS fallback request failed ({}): {}",
                        sanitize_error_text(&attempted_url),
                        sanitize_error_text(&err.to_string())
                    )
                })?;
            status = fb_resp.status();
            if status.is_success() {
                let bytes = fb_resp
                    .bytes()
                    .await
                    .context("failed to read Azure OpenAI TTS fallback audio")?;
                if bytes.is_empty() {
                    return Err(anyhow!("Azure OpenAI TTS fallback returned empty audio"));
                }
                return Ok(bytes.to_vec());
            }
            raw_err = fb_resp.text().await.unwrap_or_default();
        }
    }

    Err(anyhow!(
        "Azure OpenAI TTS API error ({status}) for {}: {}",
        sanitize_error_text(&attempted_url),
        sanitize_error_text(&raw_err)
    ))
}

async fn synthesize_with_custom_openai(
    rt: &AgentRuntime,
    text: &str,
    voice: &str,
    speed: f32,
    model_override: Option<&str>,
) -> Result<Vec<u8>> {
    let voice_cfg = rt.voice_config();
    let endpoint = build_openai_speech_url(&voice_cfg.custom_base_url)?;
    let key_env = voice_cfg.custom_api_key_env.trim();
    let api_key = if key_env.is_empty() {
        None
    } else {
        rt.secrets.get_non_placeholder(key_env)
    };
    let model = model_override.unwrap_or(DEFAULT_CUSTOM_TTS_MODEL);

    let payload = json!({
        "model": model,
        "input": text,
        "voice": voice,
        "response_format": "mp3",
        "speed": speed,
    });

    let client = Client::builder()
        .timeout(Duration::from_secs(TTS_REQUEST_TIMEOUT_SECS))
        .build()
        .context("failed to build HTTP client for Custom OpenAI-Compatible TTS")?;

    let mut req_builder = client.post(&endpoint).json(&payload);
    if let Some(ref key) = api_key {
        req_builder = req_builder.header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", key.trim()),
        );
    }

    let resp = req_builder.send().await.map_err(|err| {
        anyhow!(
            "Custom Voice TTS request failed: {}",
            sanitize_error_text(&err.to_string())
        )
    })?;

    let status = resp.status();
    if status.is_success() {
        let bytes = resp
            .bytes()
            .await
            .context("failed to read Custom Voice TTS audio")?;
        if bytes.is_empty() {
            return Err(anyhow!("Custom Voice TTS returned empty audio"));
        }
        return Ok(bytes.to_vec());
    }

    let raw_err = resp.text().await.unwrap_or_default();
    Err(anyhow!(
        "Custom Voice TTS API error ({status}): {}",
        sanitize_error_text(&raw_err)
    ))
}

// ---------------------------------------------------------------------------
// Phase 5: Spoken Mission Briefing (`GET /api/voice/mission-briefing`)
// ---------------------------------------------------------------------------

fn clip_spoken_label(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned = redact::redact_str(&collapsed);
    if cleaned.chars().count() <= max_chars {
        cleaned
    } else {
        let mut out: String = cleaned.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// Formats a concise, speech-friendly status summary for zero-latency voice checks.
pub fn format_mission_briefing_speech(
    missions: &[MissionRecord],
    pending_approvals: &[ApprovalRecord],
) -> String {
    let active: Vec<&MissionRecord> = missions.iter().filter(|m| m.status.is_active()).collect();
    let paused_budget: Vec<&MissionRecord> = missions
        .iter()
        .filter(|m| m.status == MissionStatus::PausedBudget)
        .collect();
    let interrupted: Vec<&MissionRecord> = missions
        .iter()
        .filter(|m| m.status == MissionStatus::Interrupted)
        .collect();

    if active.is_empty()
        && paused_budget.is_empty()
        && interrupted.is_empty()
        && pending_approvals.is_empty()
    {
        return "All clear. You have no active missions and no pending approvals.".to_string();
    }

    let mut sentences: Vec<String> = Vec::new();

    if !active.is_empty() {
        let titles: Vec<String> = active
            .iter()
            .take(2)
            .map(|m| clip_spoken_label(&m.title, 56))
            .collect();
        let noun = if active.len() == 1 {
            "active mission"
        } else {
            "active missions"
        };
        let suffix = if active.len() > 2 {
            format!(", and {} more", active.len() - 2)
        } else {
            String::new()
        };
        sentences.push(format!(
            "You have {} {}: {}{}.",
            active.len(),
            noun,
            titles.join(" and "),
            suffix
        ));
    } else {
        sentences.push("You have no actively running missions.".to_string());
    }

    if !paused_budget.is_empty() {
        if paused_budget.len() == 1 {
            sentences.push(format!(
                "One mission, {}, is paused at its budget limit.",
                clip_spoken_label(&paused_budget[0].title, 56)
            ));
        } else {
            sentences.push(format!(
                "{} missions are paused at their budget limits.",
                paused_budget.len()
            ));
        }
    }

    if !interrupted.is_empty() {
        let verb = if interrupted.len() == 1 {
            "1 mission was interrupted and can be resumed."
        } else {
            ""
        };
        if !verb.is_empty() {
            sentences.push(verb.to_string());
        } else {
            sentences.push(format!(
                "{} missions were interrupted and can be resumed.",
                interrupted.len()
            ));
        }
    }

    if !pending_approvals.is_empty() {
        if pending_approvals.len() == 1 {
            let a = &pending_approvals[0];
            let tool = clip_spoken_label(&a.tool_name, 40);
            let agent = clip_spoken_label(&a.agent_id, 32);
            sentences.push(format!(
                "One approval is waiting for your decision: {tool} on {agent}."
            ));
        } else {
            sentences.push(format!(
                "{} approvals are waiting for your decision.",
                pending_approvals.len()
            ));
        }
    }

    sentences.join(" ")
}

pub fn build_mission_voice_briefing(rt: &Arc<AgentRuntime>) -> Result<MissionVoiceBriefingResponse> {
    let svc = MissionService::new(Arc::clone(rt));
    let missions = svc.list_missions(&MissionListFilter {
        include_terminal: false,
        limit: Some(25),
        ..Default::default()
    })?;
    let pending_approvals_raw = rt.db.list_approvals(true)?;

    let active_count = missions.iter().filter(|m| m.status.is_active()).count();
    let waiting_approval_count = missions
        .iter()
        .filter(|m| m.status == MissionStatus::WaitingApproval)
        .count();
    let paused_budget_count = missions
        .iter()
        .filter(|m| m.status == MissionStatus::PausedBudget)
        .count();

    let spoken_summary = format_mission_briefing_speech(&missions, &pending_approvals_raw);

    let active_missions = missions
        .into_iter()
        .take(10)
        .map(|m| MissionVoiceBriefingItem {
            id: m.id,
            title: m.title,
            status: m.status.as_str().to_string(),
            mode: m.mode.as_str().to_string(),
            owner_agent_id: m.owner_agent_id,
            step_count: m.step_count,
            completed_step_count: m.completed_step_count,
            pending_approval_count: m.pending_approval_count,
            pause_reason: m.pause_reason,
        })
        .collect();

    let pending_approvals = pending_approvals_raw
        .into_iter()
        .take(10)
        .map(|a| PendingApprovalVoiceItem {
            id: a.id,
            tool_name: a.tool_name,
            agent_id: a.agent_id,
            reason: clip_spoken_label(&a.reason, 160),
            mission_id: a.mission_id,
        })
        .collect();

    Ok(MissionVoiceBriefingResponse {
        spoken_summary,
        active_count,
        waiting_approval_count,
        paused_budget_count,
        pending_approvals,
        active_missions,
    })
}

async fn mission_voice_briefing(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match build_mission_voice_briefing(&rt) {
        Ok(briefing) => (StatusCode::OK, Json(json!(briefing))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": sanitize_error_text(&err.to_string()) })),
        )
            .into_response(),
    }
}

// ---------------------------------------------------------------------------
// Track 4: Live Full-Duplex Realtime Session Broker (`POST /api/voice/realtime/session`)
// ---------------------------------------------------------------------------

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

fn sanitize_openai_realtime_voice(raw: Option<&str>) -> String {
    if let Some(candidate) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        for allowed in SUPPORTED_OPENAI_REALTIME_VOICES {
            if allowed.eq_ignore_ascii_case(candidate) {
                return (*allowed).to_string();
            }
        }
    }
    DEFAULT_OPENAI_REALTIME_VOICE.to_string()
}

fn sanitize_gemini_live_voice(raw: Option<&str>) -> String {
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

fn realtime_unavailable_response(status: StatusCode, message: impl Into<String>) -> axum::response::Response {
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

async fn build_realtime_voice_instructions(rt: &AgentRuntime) -> String {
    let continuity_cfg = rt.continuity_config();
    if !continuity_cfg.enabled {
        return JARVIS_REALTIME_VOICE_INSTRUCTIONS.to_string();
    }

    let workdir = rt.current_default_working_directory();
    let scope = crate::continuity::infer_scope_from_context(Some(&workdir), &json!({}));
    let zone = crate::continuity::infer_zone_from_context(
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
            JARVIS_REALTIME_VOICE_INSTRUCTIONS,
            rendered.prompt_block.trim()
        ),
        Ok(_) => JARVIS_REALTIME_VOICE_INSTRUCTIONS.to_string(),
        Err(err) => {
            warn!(%err, "Failed to prepare SpokenExecutive continuity context for voice session");
            JARVIS_REALTIME_VOICE_INSTRUCTIONS.to_string()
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

async fn create_realtime_session(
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

    match chosen {
        ("openai", api_key) => {
            let model = sanitize_realtime_model(req.model.as_deref(), DEFAULT_OPENAI_REALTIME_MODEL);
            let voice = sanitize_openai_realtime_voice(req.voice.as_deref());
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
            let voice = sanitize_gemini_live_voice(req.voice.as_deref());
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
// Phase 5: Thin Realtime Voice Bridge (`POST /api/voice/realtime/tool-call`)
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

async fn realtime_tool_call(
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
            if let Some((reason, _risk, _cat)) = evaluate_control_plane_gate(
                &rt.db,
                &rt.mcp_store,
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
            if let Some((reason, _risk, _cat)) = evaluate_control_plane_gate(
                &rt.db,
                &rt.mcp_store,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_body_builder_includes_file_model_format_and_language() {
        let boundary = "----TestBoundary123";
        let audio = b"\x1a\x45\xdf\xa3fake-webm-bytes";
        let body = build_openai_multipart_body(
            boundary,
            audio,
            "audio/webm;codecs=opus",
            "webm",
            "whisper-1",
            Some("en-US"),
        );

        let body_str = String::from_utf8_lossy(&body);
        assert!(body_str.starts_with("------TestBoundary123\r\n"));
        assert!(body_str.contains(
            "Content-Disposition: form-data; name=\"file\"; filename=\"audio.webm\"\r\n"
        ));
        assert!(body_str.contains("Content-Type: audio/webm\r\n\r\n"));
        assert!(body.windows(audio.len()).any(|w| w == audio));
        assert!(body_str.contains(
            "Content-Disposition: form-data; name=\"model\"\r\n\r\nwhisper-1\r\n"
        ));
        assert!(body_str.contains(
            "Content-Disposition: form-data; name=\"response_format\"\r\n\r\njson\r\n"
        ));
        assert!(body_str.contains(
            "Content-Disposition: form-data; name=\"language\"\r\n\r\nen\r\n"
        ));
        assert!(body_str.ends_with("------TestBoundary123--\r\n"));
    }

    #[test]
    fn multipart_body_omits_language_when_none_and_sanitizes_headers() {
        let body = build_openai_multipart_body(
            "B1",
            b"abc",
            "audio/ogg\r\nX-Injected: evil",
            "ogg\r\n",
            "whisper-1\r\n",
            None,
        );
        let body_str = String::from_utf8_lossy(&body);
        assert!(!body_str.contains("name=\"language\""));
        assert!(!body_str.contains("X-Injected:"));
        assert!(body_str.contains("filename=\"audio.ogg\"\r\n"));
        assert!(body_str.contains("name=\"model\"\r\n\r\nwhisper-1\r\n"));
    }

    #[test]
    fn mime_to_extension_maps_common_formats_and_strips_codec_params() {
        assert_eq!(mime_to_extension("audio/webm"), "webm");
        assert_eq!(mime_to_extension("audio/webm;codecs=opus"), "webm");
        assert_eq!(mime_to_extension("audio/ogg; codecs=opus"), "ogg");
        assert_eq!(mime_to_extension("audio/wav"), "wav");
        assert_eq!(mime_to_extension("audio/x-wav"), "wav");
        assert_eq!(mime_to_extension("audio/mpeg"), "mp3");
        assert_eq!(mime_to_extension("audio/mp4"), "m4a");
        assert_eq!(mime_to_extension("audio/m4a"), "m4a");
        assert_eq!(mime_to_extension("audio/flac"), "flac");
        assert_eq!(mime_to_extension("application/octet-stream"), "webm");
        assert_eq!(normalize_mime_type("Audio/WebM; codecs=opus"), "audio/webm");
        assert_eq!(normalize_mime_type("not-a-mime"), "audio/webm");
    }

    #[test]
    fn status_resolution_follows_priority_and_explicit_provider_modes() {
        let mut cfg = VoiceConfig::default();
        cfg.auto_send_after_dictation = true;
        cfg.auto_speak_responses = true;
        cfg.silence_timeout_ms = 1600;

        // Auto mode priority: azure_openai -> local_whisper -> openai -> gemini -> custom_openai
        let s0 = resolve_voice_status(&cfg, true, true, true, true, true);
        assert!(s0.stt_available);
        assert_eq!(s0.active_provider, "azure_openai");
        assert_eq!(
            s0.available_providers,
            vec![
                "azure_openai",
                "local_whisper",
                "openai",
                "gemini",
                "custom_openai"
            ]
        );
        assert!(s0.azure_openai_available);
        assert!(s0.local_whisper_available);
        assert!(s0.openai_stt_available);
        assert!(s0.gemini_stt_available);
        assert!(s0.custom_openai_available);
        assert!(s0.default_auto_send);
        assert!(s0.default_auto_speak);
        assert_eq!(s0.silence_timeout_ms, 1600);

        let s1 = resolve_voice_status(&cfg, false, true, true, true, true);
        assert!(s1.stt_available);
        assert_eq!(s1.active_provider, "local_whisper");
        assert_eq!(
            s1.available_providers,
            vec!["local_whisper", "openai", "gemini", "custom_openai"]
        );

        let s2 = resolve_voice_status(&cfg, false, false, true, true, true);
        assert!(s2.stt_available);
        assert_eq!(s2.active_provider, "openai");
        assert_eq!(s2.available_providers, vec!["openai", "gemini", "custom_openai"]);

        let s3 = resolve_voice_status(&cfg, false, false, false, true, true);
        assert!(s3.stt_available);
        assert_eq!(s3.active_provider, "gemini");
        assert_eq!(s3.available_providers, vec!["gemini", "custom_openai"]);

        let s3b = resolve_voice_status(&cfg, false, false, false, false, true);
        assert!(s3b.stt_available);
        assert_eq!(s3b.active_provider, "custom_openai");
        assert_eq!(s3b.available_providers, vec!["custom_openai"]);

        let s4 = resolve_voice_status(&cfg, false, false, false, false, false);
        assert!(!s4.stt_available);
        assert_eq!(s4.active_provider, "browser");
        assert!(s4.available_providers.is_empty());

        // Explicit azure_openai when available
        cfg.stt_provider = "azure_openai".to_string();
        let s_az = resolve_voice_status(&cfg, true, true, true, true, true);
        assert!(s_az.stt_available);
        assert_eq!(s_az.active_provider, "azure_openai");

        // Explicit azure_openai when unavailable falls back to browser
        let s_az_unavail = resolve_voice_status(&cfg, false, true, true, true, true);
        assert!(!s_az_unavail.stt_available);
        assert_eq!(s_az_unavail.active_provider, "browser");

        // Explicit gemini when available
        cfg.stt_provider = "gemini".to_string();
        let s5 = resolve_voice_status(&cfg, true, true, true, true, true);
        assert!(s5.stt_available);
        assert_eq!(s5.active_provider, "gemini");

        // Explicit custom_openai when available
        cfg.stt_provider = "custom_openai".to_string();
        let s_custom = resolve_voice_status(&cfg, true, true, true, true, true);
        assert!(s_custom.stt_available);
        assert_eq!(s_custom.active_provider, "custom_openai");

        // Explicit openai when unavailable falls back to browser
        cfg.stt_provider = "openai".to_string();
        let s6 = resolve_voice_status(&cfg, true, true, false, true, true);
        assert!(!s6.stt_available);
        assert_eq!(s6.active_provider, "browser");

        // Explicit browser disables backend STT even if keys exist
        cfg.stt_provider = "browser".to_string();
        let s7 = resolve_voice_status(&cfg, true, true, true, true, true);
        assert!(!s7.stt_available);
        assert_eq!(s7.active_provider, "browser");
    }

    #[test]
    fn azure_transcription_url_builder_handles_base_and_full_urls() {
        // Normal resource base URL
        let u1 = build_azure_transcription_url(
            "https://my-voice.openai.azure.com",
            "whisper",
            "2024-06-01",
        )
        .unwrap();
        assert_eq!(
            u1,
            "https://my-voice.openai.azure.com/openai/deployments/whisper/audio/transcriptions?api-version=2024-06-01"
        );

        // Trailing slash & trailing `/openai`
        let u2 = build_azure_transcription_url(
            "https://my-voice.openai.azure.com/openai/",
            "gpt-4o-mini-transcribe",
            "2025-01-01-preview",
        )
        .unwrap();
        assert_eq!(
            u2,
            "https://my-voice.openai.azure.com/openai/deployments/gpt-4o-mini-transcribe/audio/transcriptions?api-version=2025-01-01-preview"
        );

        // Already-full URL pasted into endpoint does NOT double paths
        let full = "https://my-voice.openai.azure.com/openai/deployments/whisper/audio/transcriptions?api-version=2024-06-01";
        let u3 = build_azure_transcription_url(full, "whisper", "2024-06-01").unwrap();
        assert_eq!(u3, full);

        // Full path missing api-version query appends it cleanly
        let u4 = build_azure_transcription_url(
            "https://my-voice.openai.azure.com/openai/deployments/whisper/audio/transcriptions",
            "",
            "2024-06-01",
        )
        .unwrap();
        assert_eq!(u4, full);

        // Deployment-level URL missing `/audio/transcriptions`
        let u5 = build_azure_transcription_url(
            "https://my-voice.openai.azure.com/openai/deployments/whisper/",
            "whisper",
            "2024-06-01",
        )
        .unwrap();
        assert_eq!(u5, full);

        // Missing endpoint or missing deployment fails validation
        assert!(build_azure_transcription_url("", "whisper", "2024-06-01").is_err());
        assert!(build_azure_transcription_url("https://my-voice.openai.azure.com", "", "2024-06-01").is_err());
    }

    #[test]
    fn azure_foundry_url_normalization_version_upgrade_and_fallback() {
        // Foundry project endpoint + gpt-4o-mini-transcribe with empty or legacy 2024-06-01 version
        let expected_foundry = "https://my-foundry.services.ai.azure.com/openai/deployments/gpt-4o-mini-transcribe/audio/transcriptions?api-version=2025-03-01-preview";
        assert_eq!(
            build_azure_transcription_url(
                "https://my-foundry.services.ai.azure.com/api/projects/my-proj",
                "gpt-4o-mini-transcribe",
                "",
            )
            .unwrap(),
            expected_foundry
        );
        assert_eq!(
            build_azure_transcription_url(
                "https://my-foundry.services.ai.azure.com/api/projects/my-proj/",
                "gpt-4o-mini-transcribe",
                "2024-06-01",
            )
            .unwrap(),
            expected_foundry
        );

        // Foundry `/models` and `/models/...` endpoints strip `/models`
        assert_eq!(
            build_azure_transcription_url(
                "https://my-foundry.services.ai.azure.com/models",
                "gpt-4o-mini-transcribe",
                "2024-06-01",
            )
            .unwrap(),
            expected_foundry
        );
        assert_eq!(
            build_azure_transcription_url(
                "https://my-foundry.services.ai.azure.com/models/chat/completions",
                "gpt-4o-transcribe",
                "2024-06-01",
            )
            .unwrap(),
            "https://my-foundry.services.ai.azure.com/openai/deployments/gpt-4o-transcribe/audio/transcriptions?api-version=2025-03-01-preview"
        );

        // Full Foundry Target URI with explicit api-version is preserved verbatim
        let full_foundry_uri = "https://my-foundry.cognitiveservices.azure.com/openai/deployments/gpt-4o-mini-transcribe/audio/transcriptions?api-version=2025-04-01-preview";
        assert_eq!(
            build_azure_transcription_url(full_foundry_uri, "", "2024-06-01").unwrap(),
            full_foundry_uri
        );

        // Foundry Target URI with a different operation suffix normalizes cleanly to /audio/transcriptions
        assert_eq!(
            build_azure_transcription_url(
                "https://my-foundry.cognitiveservices.azure.com/openai/deployments/gpt-4o-mini-transcribe/audio/translations?api-version=2025-04-01-preview",
                "",
                "2024-06-01",
            )
            .unwrap(),
            full_foundry_uri
        );

        // Target URI without query string upgrades legacy 2024-06-01 for transcribe deployments
        assert_eq!(
            build_azure_transcription_url(
                "https://my-foundry.services.ai.azure.com/openai/deployments/gpt-4o-mini-transcribe/audio/transcriptions",
                "",
                "2024-06-01",
            )
            .unwrap(),
            expected_foundry
        );

        // Explicit OpenAI v1 audio transcriptions endpoint is preserved verbatim
        let v1_url = "https://my-foundry.services.ai.azure.com/openai/v1/audio/transcriptions";
        assert_eq!(
            build_azure_transcription_url(v1_url, "gpt-4o-mini-transcribe", "2024-06-01").unwrap(),
            v1_url
        );
        let v1_with_query =
            "https://my-foundry.services.ai.azure.com/openai/v1/audio/transcriptions?api-version=preview";
        assert_eq!(
            build_azure_transcription_url(v1_with_query, "gpt-4o-mini-transcribe", "2024-06-01")
                .unwrap(),
            v1_with_query
        );

        // Classic whisper with explicit 2024-06-01 stays 2024-06-01; empty defaults to 2025-03-01-preview
        assert_eq!(
            build_azure_transcription_url("https://my-voice.openai.azure.com", "whisper", "2024-06-01")
                .unwrap(),
            "https://my-voice.openai.azure.com/openai/deployments/whisper/audio/transcriptions?api-version=2024-06-01"
        );
        assert_eq!(
            build_azure_transcription_url("https://my-voice.openai.azure.com", "whisper", "")
                .unwrap(),
            "https://my-voice.openai.azure.com/openai/deployments/whisper/audio/transcriptions?api-version=2025-03-01-preview"
        );

        // Fallback URL conversion: only *.services.ai.azure.com is rewritten to *.cognitiveservices.azure.com
        assert_eq!(
            azure_foundry_fallback_url(expected_foundry).as_deref(),
            Some("https://my-foundry.cognitiveservices.azure.com/openai/deployments/gpt-4o-mini-transcribe/audio/transcriptions?api-version=2025-03-01-preview")
        );
        assert_eq!(
            azure_foundry_fallback_url("https://MY-FOUNDRY.SERVICES.AI.AZURE.COM/openai/v1/audio/transcriptions").as_deref(),
            Some("https://MY-FOUNDRY.cognitiveservices.azure.com/openai/v1/audio/transcriptions")
        );
        assert_eq!(
            azure_foundry_fallback_url("https://my-foundry.services.ai.azure.com:443/openai/deployments/gpt-4o-mini-transcribe/audio/transcriptions?api-version=2025-03-01-preview").as_deref(),
            Some("https://my-foundry.cognitiveservices.azure.com:443/openai/deployments/gpt-4o-mini-transcribe/audio/transcriptions?api-version=2025-03-01-preview")
        );
        assert_eq!(
            azure_foundry_fallback_url("https://my-voice.openai.azure.com/openai/deployments/whisper/audio/transcriptions?api-version=2024-06-01"),
            None
        );
        assert_eq!(
            azure_foundry_fallback_url(full_foundry_uri),
            None
        );
        assert_eq!(
            azure_foundry_fallback_url("https://api.custom-gateway.example.com/services.ai.azure.com/openai/deployments/whisper/audio/transcriptions"),
            None
        );
        assert_eq!(
            azure_foundry_fallback_url("https://my-apim.azure-api.net/openai/deployments/whisper/audio/transcriptions"),
            None
        );

        // 404 error formatting includes sanitized URL and actionable Foundry hint
        let err_404 = format_azure_http_error(
            reqwest::StatusCode::NOT_FOUND,
            expected_foundry,
            r#"{"error":{"code":"404","message":"Resource not found"}}"#,
        );
        assert!(err_404.contains(expected_foundry));
        assert!(err_404.contains("check that Deployment Name matches Azure AI Foundry -> Models + endpoints, or paste the deployment's full Target URI"));

        let err_401 = format_azure_http_error(
            reqwest::StatusCode::UNAUTHORIZED,
            expected_foundry,
            "Access denied",
        );
        assert!(err_401.contains(expected_foundry));
        assert!(!err_401.contains("Models + endpoints"));
    }

    #[test]
    fn openai_transcription_url_builder_and_local_detection() {
        assert_eq!(
            build_openai_transcription_url("https://api.openai.com/v1").unwrap(),
            "https://api.openai.com/v1/audio/transcriptions"
        );
        assert_eq!(
            build_openai_transcription_url("https://api.groq.com/openai/v1/audio/transcriptions").unwrap(),
            "https://api.groq.com/openai/v1/audio/transcriptions"
        );
        assert!(build_openai_transcription_url("   ").is_err());

        assert!(is_local_voice_endpoint("http://127.0.0.1:8000/v1"));
        assert!(is_local_voice_endpoint("http://localhost:8000/v1"));
        assert!(is_local_voice_endpoint("http://[::1]:8000/v1"));
        assert!(!is_local_voice_endpoint("https://api.groq.com/openai/v1"));
    }

    #[test]
    fn voice_secret_resolution_strict_isolation_and_azure_target_uri() {
        use crate::bus::EventBus;
        use crate::harness::copilot::CopilotSdkHarness;
        use crate::mcp_store::McpStore;
        use crate::wiki::KnowledgeBase;
        use jarvis_core::JarvisConfig;
        use std::sync::RwLock as StdRwLock;

        let dir = std::env::temp_dir().join(format!("jarvis-voice-sec-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        let mut cfg = JarvisConfig::default();
        cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
        cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
        cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();
        cfg.providers.copilot.mock_mode = true;

        // Use unique key env names so ambient process env vars cannot interfere.
        let suffix = Uuid::new_v4().simple().to_string();
        let chat_gemini_env = format!("TEST_CHAT_GEMINI_KEY_{suffix}");
        let chat_openai_env = format!("TEST_CHAT_OPENAI_KEY_{suffix}");
        let voice_gemini_env = format!("VOICE_TEST_GEMINI_{suffix}");
        let voice_openai_env = format!("VOICE_TEST_OPENAI_{suffix}");
        let voice_azure_env = format!("VOICE_TEST_AZURE_{suffix}");

        cfg.providers.gemini.api_key_env = chat_gemini_env.clone();
        cfg.providers.openai_compat.api_key_env = chat_openai_env.clone();
        cfg.voice.gemini_api_key_env = voice_gemini_env.clone();
        cfg.voice.openai_api_key_env = voice_openai_env.clone();
        cfg.voice.azure_api_key_env = voice_azure_env.clone();

        let db = Arc::new(crate::db::Database::open(Path::new(&cfg.daemon.db_path)).unwrap());
        let secrets = Arc::new(SecretStore::new_in_memory(Arc::clone(&db), true));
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
        let rt = AgentRuntime::new_with_copilot_cfg(
            cfg.clone(),
            db,
            bus,
            harness,
            live_copilot,
            mcp_store,
            Arc::clone(&secrets),
            kb,
            Vec::new(),
        );

        // Configure chat LLM keys (both configured provider env vars and default chat env names).
        secrets
            .set_secret(&chat_gemini_env, "AIzaChatGeminiOnlyKey1234", "provider", "test")
            .unwrap();
        secrets
            .set_secret(&chat_openai_env, "sk-chat-openai-only-1234", "provider", "test")
            .unwrap();
        secrets
            .set_secret("GEMINI_API_KEY", "AIzaDefaultChatGeminiKey1234", "provider", "test")
            .unwrap();
        secrets
            .set_secret(
                "JARVIS_OPENAI_API_KEY",
                "sk-default-chat-openai-1234",
                "provider",
                "test",
            )
            .unwrap();

        let mut voice_cfg = rt.voice_config();

        // Strict isolation: chat LLM keys MUST NOT satisfy Voice Gemini or Voice OpenAI.
        assert!(resolve_gemini_voice_secret(&rt, &voice_cfg).is_none());
        assert!(!is_gemini_voice_key_configured(&rt, &voice_cfg));
        assert!(resolve_openai_voice_secret(&rt, &voice_cfg).is_none());
        assert!(!is_openai_voice_key_configured(&rt, &voice_cfg));
        assert!(!is_azure_voice_key_configured(&rt, &voice_cfg));

        // Even if dedicated voice env names are cleared to defaults, chat keys still must not leak.
        let mut default_env_voice = voice_cfg.clone();
        default_env_voice.gemini_api_key_env.clear();
        default_env_voice.openai_api_key_env.clear();
        if std::env::var("VOICE_GEMINI_API_KEY").is_err() {
            assert!(resolve_gemini_voice_secret(&rt, &default_env_voice).is_none());
            assert!(!is_gemini_voice_key_configured(&rt, &default_env_voice));
        }
        if std::env::var("VOICE_OPENAI_API_KEY").is_err() {
            assert!(resolve_openai_voice_secret(&rt, &default_env_voice).is_none());
            assert!(!is_openai_voice_key_configured(&rt, &default_env_voice));
        }

        // Setting dedicated Voice Gemini / OpenAI keys activates ONLY their respective providers.
        secrets
            .set_secret(&voice_gemini_env, "AIzaDedicatedVoiceGemini9999", "voice", "test")
            .unwrap();
        let resolved_gemini = resolve_gemini_voice_secret(&rt, &voice_cfg).unwrap();
        assert_eq!(resolved_gemini.0, voice_gemini_env);
        assert_eq!(resolved_gemini.1, "AIzaDedicatedVoiceGemini9999");
        assert!(is_gemini_voice_key_configured(&rt, &voice_cfg));
        assert!(!is_openai_voice_key_configured(&rt, &voice_cfg));

        secrets
            .set_secret(&voice_openai_env, "sk-dedicated-voice-openai-8888", "voice", "test")
            .unwrap();
        let resolved_openai = resolve_openai_voice_secret(&rt, &voice_cfg).unwrap();
        assert_eq!(resolved_openai.0, voice_openai_env);
        assert_eq!(resolved_openai.1, "sk-dedicated-voice-openai-8888");
        assert!(is_openai_voice_key_configured(&rt, &voice_cfg));

        // Azure OpenAI: full Target URI containing `/openai/deployments/<dep>` works even when `azure_deployment` is empty.
        voice_cfg.azure_endpoint =
            "https://my-voice.cognitiveservices.azure.com/openai/deployments/gpt-4o-mini-transcribe/audio/transcriptions?api-version=2025-03-01-preview"
                .to_string();
        voice_cfg.azure_deployment.clear();
        assert_eq!(
            extract_azure_deployment_from_url(&voice_cfg.azure_endpoint).as_deref(),
            Some("gpt-4o-mini-transcribe")
        );
        assert_eq!(
            extract_azure_deployment_from_url(
                "https://my-voice.openai.azure.com/OPENAI/DEPLOYMENTS/whisper#section"
            )
            .as_deref(),
            Some("whisper")
        );
        assert_eq!(
            extract_azure_deployment_from_url("https://my-voice.openai.azure.com/openai/deployments/"),
            None
        );

        // Placeholder Azure key must NOT mark Azure Voice as configured or available.
        secrets
            .set_secret(&voice_azure_env, "sk-your-key-here", "voice", "test")
            .unwrap();
        assert!(!is_azure_voice_key_configured(&rt, &voice_cfg));
        assert!(!is_azure_openai_available(&rt, &voice_cfg));

        // Real Azure key + full Target URI (with empty azure_deployment) makes Azure Voice available.
        secrets
            .set_secret(&voice_azure_env, "az-real-voice-key-12345678", "voice", "test")
            .unwrap();
        assert!(is_azure_voice_key_configured(&rt, &voice_cfg));
        assert!(is_azure_openai_available(&rt, &voice_cfg));

        // Explicit /openai/v1/audio/transcriptions endpoint requires azure_deployment to be set.
        voice_cfg.azure_endpoint =
            "https://my-foundry.services.ai.azure.com/openai/v1/audio/transcriptions".to_string();
        voice_cfg.azure_deployment.clear();
        assert!(!is_azure_openai_available(&rt, &voice_cfg));
        voice_cfg.azure_deployment = "gpt-4o-mini-transcribe".to_string();
        assert!(is_azure_openai_available(&rt, &voice_cfg));

        crate::redact::set_runtime_secrets(Vec::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decode_audio_payload_validates_data_urls_and_enforces_size_limit() {
        let sample = b"hello audio bytes";
        let b64 = BASE64_STANDARD.encode(sample);

        // Standard base64
        let decoded = decode_audio_payload(&b64, "audio/webm;codecs=opus", MAX_AUDIO_BYTES)
            .expect("valid base64");
        assert_eq!(decoded.bytes, sample);
        assert_eq!(decoded.clean_mime, "audio/webm");
        assert_eq!(decoded.extension, "webm");

        // Data URL prefix with empty mime_type inherits MIME from data URL
        let data_url = format!("data:audio/wav;base64,{b64}");
        let decoded_url =
            decode_audio_payload(&data_url, "", MAX_AUDIO_BYTES).expect("valid data url");
        assert_eq!(decoded_url.bytes, sample);
        assert_eq!(decoded_url.clean_mime, "audio/wav");
        assert_eq!(decoded_url.extension, "wav");

        // Rejects empty
        assert!(matches!(
            decode_audio_payload("   ", "audio/webm", MAX_AUDIO_BYTES),
            Err(AudioDecodeError::BadRequest(_))
        ));

        // Rejects invalid base64
        assert!(matches!(
            decode_audio_payload("!!!not-base64!!!", "audio/webm", MAX_AUDIO_BYTES),
            Err(AudioDecodeError::BadRequest(_))
        ));

        // Rejects decoded payload exceeding limit (both exact limit + 1 and large encoded)
        let exact_over = vec![0u8; 33];
        let exact_over_b64 = BASE64_STANDARD.encode(&exact_over);
        assert!(matches!(
            decode_audio_payload(&exact_over_b64, "audio/wav", 32),
            Err(AudioDecodeError::PayloadTooLarge(_))
        ));

        let way_over = vec![0u8; 256];
        let way_over_b64 = BASE64_STANDARD.encode(&way_over);
        assert!(matches!(
            decode_audio_payload(&way_over_b64, "audio/wav", 32),
            Err(AudioDecodeError::PayloadTooLarge(_))
        ));

        // Real 15 MB + 1 byte rejection
        let over_15mb_b64 = BASE64_STANDARD.encode(vec![1u8; MAX_AUDIO_BYTES + 1]);
        assert!(matches!(
            decode_audio_payload(&over_15mb_b64, "audio/webm", MAX_AUDIO_BYTES),
            Err(AudioDecodeError::PayloadTooLarge(_))
        ));
    }

    #[test]
    fn clean_whisper_transcript_strips_blank_audio_markers() {
        let raw = "  [BLANK_AUDIO]\n  Hello Jarvis  \n  how are you? \n[blank_audio]\n";
        assert_eq!(clean_whisper_transcript(raw), "Hello Jarvis how are you?");
    }

    #[test]
    fn sanitize_error_text_redacts_api_keys() {
        let raw = "Upstream error with Authorization: Bearer sk-1234567890abcdef and AIzaSyDummyKey123456";
        let sanitized = sanitize_error_text(raw);
        assert!(!sanitized.contains("sk-1234567890abcdef"));
        assert!(!sanitized.contains("AIzaSyDummyKey123456"));
        assert!(sanitized.contains(redact::REDACTED));
    }

    fn make_voice_test_runtime() -> (PathBuf, Arc<AgentRuntime>) {
        use crate::bus::EventBus;
        use crate::harness::copilot::CopilotSdkHarness;
        use crate::mcp_store::McpStore;
        use crate::wiki::KnowledgeBase;
        use jarvis_core::JarvisConfig;
        use std::sync::RwLock as StdRwLock;

        let dir = std::env::temp_dir().join(format!("jarvis-voice-p5-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        let suffix = Uuid::new_v4().simple().to_string();
        let mut cfg = JarvisConfig::default();
        cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
        cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
        cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();
        cfg.providers.copilot.mock_mode = true;
        cfg.voice.openai_api_key_env = format!("VOICE_P5_OPENAI_{suffix}");
        cfg.voice.azure_api_key_env = format!("VOICE_P5_AZURE_{suffix}");
        cfg.voice.gemini_api_key_env = format!("VOICE_P5_GEMINI_{suffix}");
        cfg.voice.custom_api_key_env = format!("VOICE_P5_CUSTOM_{suffix}");
        cfg.voice.custom_base_url.clear();
        cfg.voice.azure_endpoint.clear();

        let db = Arc::new(crate::db::Database::open(Path::new(&cfg.daemon.db_path)).unwrap());
        let secrets = Arc::new(SecretStore::new_in_memory(Arc::clone(&db), true));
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

        let jarvis_agent = AgentDefinition {
            meta: AgentFrontmatter {
                id: "jarvis".to_string(),
                name: "Jarvis".to_string(),
                version: "1.0.0".to_string(),
                description: "Primary assistant".to_string(),
                enabled: true,
                provider: None,
                model: None,
                working_directory: None,
                permission_mode: None,
                agent_mode: None,
                fresh_thread_per_run: None,
                max_steps: 8,
                triggers: vec![TriggerSpec::Manual],
                mcp_servers: Vec::new(),
                tools: Vec::new(),
                permissions: AgentPermissions::default(),
                archived: false,
                archived_at: None,
                archetype: None,
                autonomy_tier: Some(AutonomyTier::Recommend),
                default_budget: None,
                memory_scope: None,
                tags: Vec::new(),
                draft: false,
                last_dry_run_at: None,
                last_dry_run_passed: None,
            },
            instructions: "You are Jarvis.".to_string(),
            source_path: dir.join("AGENT.md"),
        };

        let rt = Arc::new(AgentRuntime::new_with_copilot_cfg(
            cfg,
            db,
            bus,
            harness,
            live_copilot,
            mcp_store,
            secrets,
            kb,
            vec![jarvis_agent],
        ));
        (dir, rt)
    }

    #[test]
    fn voice_status_detects_tts_providers_and_realtime_bridge() {
        let mut cfg = VoiceConfig::default();

        // None configured -> browser fallback, realtime bridge still available
        let none = resolve_voice_status(&cfg, false, false, false, false, false);
        assert!(!none.tts_available);
        assert_eq!(none.tts_provider, "browser");
        assert!(none.realtime_bridge_available);
        assert!(none.supported_tts_voices.is_empty());

        // OpenAI configured -> openai neural TTS
        let openai = resolve_voice_status(&cfg, false, false, true, false, false);
        assert!(openai.tts_available);
        assert_eq!(openai.tts_provider, "openai");
        assert!(openai.supported_tts_voices.iter().any(|v| v == "nova"));

        // Azure only -> azure_openai neural TTS
        let azure = resolve_voice_status(&cfg, true, false, false, false, false);
        assert!(azure.tts_available);
        assert_eq!(azure.tts_provider, "azure_openai");
        assert!(!azure.supported_tts_voices.is_empty());

        // Custom OpenAI only -> custom_openai neural TTS
        let custom = resolve_voice_status(&cfg, false, false, false, false, true);
        assert!(custom.tts_available);
        assert_eq!(custom.tts_provider, "custom_openai");

        // Explicit Azure preference wins when both OpenAI and Azure are configured
        cfg.stt_provider = "azure_openai".to_string();
        let pref_az = resolve_voice_status(&cfg, true, false, true, false, false);
        assert!(pref_az.tts_available);
        assert_eq!(pref_az.tts_provider, "azure_openai");

        // Backward-compatible JSON deserialization when new fields are omitted
        let legacy_json = json!({
            "stt_available": false,
            "active_provider": "browser",
            "available_providers": [],
            "azure_openai_available": false,
            "openai_stt_available": false,
            "gemini_stt_available": false,
            "custom_openai_available": false,
            "local_whisper_available": false,
            "default_auto_send": false,
            "default_auto_speak": false,
            "silence_timeout_ms": 1400
        });
        let parsed: VoiceStatusResponse = serde_json::from_value(legacy_json).unwrap();
        assert!(!parsed.tts_available);
        assert_eq!(parsed.tts_provider, "browser");
        assert!(!parsed.realtime_bridge_available);
        assert!(parsed.supported_tts_voices.is_empty());
    }

    #[tokio::test]
    async fn speak_endpoint_validates_input_redacts_secrets_and_returns_fallback_when_unconfigured() {
        use axum::body::Body;
        use axum::http::{Method, Request};
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        // Unit-level text sanitization, clamping, and secret redaction
        assert!(sanitize_tts_text("   \n\t ").is_err());
        let long_text = "a".repeat(MAX_TTS_TEXT_CHARS + 500);
        let clamped = sanitize_tts_text(&long_text).unwrap();
        assert_eq!(clamped.chars().count(), MAX_TTS_TEXT_CHARS);
        let secret_text = "Use key sk-1234567890abcdef123456 to connect.";
        let clean = sanitize_tts_text(secret_text).unwrap();
        assert!(!clean.contains("sk-1234567890abcdef123456"));
        assert!(clean.contains(redact::REDACTED));

        assert_eq!(
            build_openai_speech_url("https://api.openai.com/v1").unwrap(),
            "https://api.openai.com/v1/audio/speech"
        );
        assert_eq!(
            build_openai_speech_url("https://api.openai.com/v1/audio/transcriptions").unwrap(),
            "https://api.openai.com/v1/audio/speech"
        );
        assert_eq!(
            build_azure_speech_url("https://my-voice.openai.azure.com", "tts", "2025-03-01-preview")
                .unwrap(),
            "https://my-voice.openai.azure.com/openai/deployments/tts/audio/speech?api-version=2025-03-01-preview"
        );

        let (dir, rt) = make_voice_test_runtime();
        let app = router().with_state(Arc::clone(&rt));

        // 1. Empty text -> 400 BAD_REQUEST with browser fallback hint
        let empty_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/voice/speak")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "text": "   " }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(empty_resp.status(), StatusCode::BAD_REQUEST);
        let empty_bytes = empty_resp.into_body().collect().await.unwrap().to_bytes();
        let empty_json: Value = serde_json::from_slice(&empty_bytes).unwrap();
        assert_eq!(empty_json["fallback"], "browser");

        // 2. Valid text with no cloud TTS key configured -> 503 SERVICE_UNAVAILABLE + fallback: browser
        let unconf_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/voice/speak")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "text": "Hello Jarvis", "voice": "nova", "speed": 1.1 }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unconf_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let unconf_bytes = unconf_resp.into_body().collect().await.unwrap().to_bytes();
        let unconf_json: Value = serde_json::from_slice(&unconf_bytes).unwrap();
        assert_eq!(unconf_json["fallback"], "browser");

        // 3. Unknown provider -> 400 BAD_REQUEST
        let bad_prov = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/voice/speak")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "text": "Hello", "provider": "invalid_tts" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_prov.status(), StatusCode::BAD_REQUEST);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn mission_briefing_formats_concise_spoken_summary_and_counts() {
        use crate::db::missions::NewMissionParams;
        use axum::body::Body;
        use axum::http::{Method, Request};
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let (dir, rt) = make_voice_test_runtime();
        let app = router().with_state(Arc::clone(&rt));

        // 1. Empty state -> "All clear..."
        let empty_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/voice/mission-briefing")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(empty_resp.status(), StatusCode::OK);
        let body = empty_resp.into_body().collect().await.unwrap().to_bytes();
        let b0: MissionVoiceBriefingResponse = serde_json::from_slice(&body).unwrap();
        assert_eq!(b0.active_count, 0);
        assert_eq!(b0.paused_budget_count, 0);
        assert!(b0.spoken_summary.contains("All clear"));

        // 2. Seed one running mission + one paused_budget mission + one pending approval
        let _m1 = rt
            .db
            .create_mission(NewMissionParams {
                title: "Refactor auth layer".to_string(),
                goal: "Clean up auth middleware".to_string(),
                mode: MissionMode::Single,
                status: MissionStatus::Running,
                source: MissionSource::Manual,
                source_ref: None,
                idempotency_key: None,
                owner_agent_id: "jarvis".to_string(),
                coordinator_thread_id: None,
                swarm_id: None,
                working_directory: None,
                model: None,
                autonomy_tier: AutonomyTier::Recommend,
                priority: "normal".to_string(),
                budget: MissionBudget::standard(),
                correlation_id: Uuid::new_v4().to_string(),
                metadata: json!({}),
            })
            .unwrap();

        let _m2 = rt
            .db
            .create_mission(NewMissionParams {
                title: "Deep repo audit".to_string(),
                goal: "Audit all crates".to_string(),
                mode: MissionMode::Swarm,
                status: MissionStatus::PausedBudget,
                source: MissionSource::Manual,
                source_ref: None,
                idempotency_key: None,
                owner_agent_id: "jarvis".to_string(),
                coordinator_thread_id: None,
                swarm_id: None,
                working_directory: None,
                model: None,
                autonomy_tier: AutonomyTier::Recommend,
                priority: "normal".to_string(),
                budget: MissionBudget::standard(),
                correlation_id: Uuid::new_v4().to_string(),
                metadata: json!({}),
            })
            .unwrap();

        let thread = rt.db.create_thread("jarvis", "Voice test thread").unwrap();
        let run = rt
            .db
            .create_run("jarvis", &thread.id, &Uuid::new_v4().to_string(), "chat")
            .unwrap();
        rt.db
            .create_approval_full(
                &Uuid::new_v4().to_string(),
                &run.id,
                &thread.id,
                "jarvis",
                "powershell",
                json!({ "command": "git status" }),
                "Run shell command",
                None,
                None,
            )
            .unwrap();

        let filled_resp = app
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/voice/mission-briefing")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(filled_resp.status(), StatusCode::OK);
        let body2 = filled_resp.into_body().collect().await.unwrap().to_bytes();
        let b1: MissionVoiceBriefingResponse = serde_json::from_slice(&body2).unwrap();
        assert_eq!(b1.active_count, 1);
        assert_eq!(b1.paused_budget_count, 1);
        assert_eq!(b1.pending_approvals.len(), 1);
        assert!(b1.spoken_summary.contains("Refactor auth layer"));
        assert!(b1.spoken_summary.contains("Deep repo audit"));
        assert!(b1.spoken_summary.contains("paused at its budget limit"));
        assert!(b1.spoken_summary.contains("powershell"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn realtime_tool_call_dispatches_mission_tools_and_rejects_unknown_or_shell_tools() {
        use axum::body::Body;
        use axum::http::{Method, Request};
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let (dir, rt) = make_voice_test_runtime();
        let app = router().with_state(Arc::clone(&rt));

        // 1. Rejects arbitrary shell / unknown tools with 403 FORBIDDEN
        for blocked in ["shell", "powershell", "write_file", "unknown_tool"] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(Method::POST)
                        .uri("/api/voice/realtime/tool-call")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({ "tool": blocked, "arguments": { "cmd": "whoami" } }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "realtime bridge must reject `{blocked}`"
            );
        }

        // 2. Rejects elevated `execute` autonomy tier creation via PolicyEngine gate
        let escalated = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/voice/realtime/tool-call")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "tool": "create_mission",
                            "arguments": {
                                "goal": "Escalate privileges",
                                "autonomy_tier": "execute",
                                "auto_start": false
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(escalated.status(), StatusCode::FORBIDDEN);

        // 3. Dispatches create_mission (auto_start: false) cleanly
        let created = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/voice/realtime/tool-call")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "tool": "create_mission",
                            "arguments": {
                                "title": "Summarize PRs",
                                "goal": "Summarize open pull requests",
                                "auto_start": false
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::CREATED);
        let created_bytes = created.into_body().collect().await.unwrap().to_bytes();
        let created_json: RealtimeVoiceToolCallResponse =
            serde_json::from_slice(&created_bytes).unwrap();
        assert!(created_json.ok);
        assert!(created_json
            .spoken_summary
            .as_deref()
            .unwrap_or("")
            .contains("Summarize PRs"));
        let mission_id = created_json
            .result
            .as_ref()
            .and_then(|v| v.pointer("/mission/id"))
            .and_then(|v| v.as_str())
            .unwrap()
            .to_string();

        // 4. Dispatches list_missions & mission_briefing
        let listed = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/voice/realtime/tool-call")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "tool": "list_missions", "arguments": {} }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(listed.status(), StatusCode::OK);
        let listed_bytes = listed.into_body().collect().await.unwrap().to_bytes();
        let listed_json: RealtimeVoiceToolCallResponse =
            serde_json::from_slice(&listed_bytes).unwrap();
        assert!(listed_json.ok);
        assert_eq!(
            listed_json
                .result
                .as_ref()
                .and_then(|v| v.get("missions"))
                .and_then(|v| v.as_array())
                .map(|a| a.len()),
            Some(1)
        );

        let briefing = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/voice/realtime/tool-call")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "tool": "mission_briefing", "arguments": {} }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(briefing.status(), StatusCode::OK);
        let brief_bytes = briefing.into_body().collect().await.unwrap().to_bytes();
        let brief_json: RealtimeVoiceToolCallResponse =
            serde_json::from_slice(&brief_bytes).unwrap();
        assert!(brief_json.ok);
        assert!(brief_json
            .spoken_summary
            .as_deref()
            .unwrap_or("")
            .contains("Summarize PRs"));

        // 5. Dispatches cancel_mission cleanly
        let canceled = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/voice/realtime/tool-call")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "tool": "cancel_mission",
                            "arguments": { "mission_id": mission_id }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(canceled.status(), StatusCode::OK);
        let cancel_bytes = canceled.into_body().collect().await.unwrap().to_bytes();
        let cancel_json: RealtimeVoiceToolCallResponse =
            serde_json::from_slice(&cancel_bytes).unwrap();
        assert!(cancel_json.ok);
        assert_eq!(
            cancel_json
                .result
                .as_ref()
                .and_then(|v| v.get("status"))
                .and_then(|v| v.as_str()),
            Some("canceled")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn realtime_session_tool_schemas_match_allowlist_and_urls_normalize() {
        let openai_tools = build_realtime_voice_tools_openai();
        let gemini_tools = build_realtime_voice_tools_gemini();

        assert_eq!(openai_tools.len(), ALLOWED_REALTIME_VOICE_TOOLS.len());
        assert_eq!(gemini_tools.len(), ALLOWED_REALTIME_VOICE_TOOLS.len());

        let openai_names: Vec<&str> = openai_tools
            .iter()
            .map(|t| t.get("name").and_then(|v| v.as_str()).unwrap_or(""))
            .collect();
        let gemini_names: Vec<&str> = gemini_tools
            .iter()
            .map(|t| t.get("name").and_then(|v| v.as_str()).unwrap_or(""))
            .collect();

        assert_eq!(openai_names, ALLOWED_REALTIME_VOICE_TOOLS);
        assert_eq!(gemini_names, ALLOWED_REALTIME_VOICE_TOOLS);

        for tool in &openai_tools {
            assert_eq!(tool.get("type").and_then(|v| v.as_str()), Some("function"));
            assert!(!tool
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .is_empty());
            assert_eq!(
                tool.pointer("/parameters/type").and_then(|v| v.as_str()),
                Some("object")
            );
        }

        // Gemini Schema proto rejects `additionalProperties`; ensure it is stripped cleanly.
        for decl in &gemini_tools {
            let serialized = decl.to_string();
            assert!(!serialized.contains("additionalProperties"));
            assert_eq!(
                decl.pointer("/parameters/type").and_then(|v| v.as_str()),
                Some("object")
            );
        }

        assert_eq!(
            build_openai_realtime_sessions_url("https://api.openai.com/v1/"),
            "https://api.openai.com/v1/realtime/sessions"
        );
        assert_eq!(
            build_openai_realtime_sessions_url("https://api.openai.com/v1/audio/transcriptions"),
            "https://api.openai.com/v1/realtime/sessions"
        );
        assert_eq!(
            build_openai_realtime_webrtc_url("https://api.openai.com/v1", "gpt-4o-realtime-preview"),
            "https://api.openai.com/v1/realtime?model=gpt-4o-realtime-preview"
        );
        assert_eq!(
            build_gemini_live_ws_url("https://generativelanguage.googleapis.com/v1beta"),
            "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent"
        );
        assert_eq!(sanitize_openai_realtime_voice(Some("CORAL")), "coral");
        assert_eq!(
            sanitize_openai_realtime_voice(Some("nova")),
            DEFAULT_OPENAI_REALTIME_VOICE
        );
        assert_eq!(sanitize_gemini_live_voice(Some("kore")), "Kore");
        assert_eq!(
            sanitize_gemini_live_voice(Some("nova")),
            DEFAULT_GEMINI_LIVE_VOICE
        );
    }

    #[tokio::test]
    async fn realtime_session_endpoint_returns_503_fallback_and_detects_realtime_providers() {
        use axum::body::Body;
        use axum::http::{Method, Request};
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        // Isolate both dedicated voice envs AND fallback provider envs from host environment
        let (dir, rt) = {
            use crate::bus::EventBus;
            use crate::harness::copilot::CopilotSdkHarness;
            use crate::mcp_store::McpStore;
            use crate::wiki::KnowledgeBase;
            use jarvis_core::JarvisConfig;
            use std::sync::RwLock as StdRwLock;

            let dir = std::env::temp_dir().join(format!("jarvis-voice-rt-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let suffix = Uuid::new_v4().simple().to_string();

            let mut cfg = JarvisConfig::default();
            cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
            cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
            cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();
            cfg.providers.copilot.mock_mode = true;
            cfg.providers.openai_compat.api_key_env = format!("TEST_RT_OPENAI_FB_{suffix}");
            cfg.providers.gemini.api_key_env = format!("TEST_RT_GEMINI_FB_{suffix}");
            cfg.voice.openai_api_key_env = format!("TEST_RT_OPENAI_{suffix}");
            cfg.voice.gemini_api_key_env = format!("TEST_RT_GEMINI_{suffix}");
            cfg.voice.azure_api_key_env = format!("TEST_RT_AZURE_{suffix}");
            cfg.voice.custom_api_key_env = format!("TEST_RT_CUSTOM_{suffix}");
            cfg.voice.custom_base_url.clear();
            cfg.voice.azure_endpoint.clear();

            let db = Arc::new(crate::db::Database::open(Path::new(&cfg.daemon.db_path)).unwrap());
            let secrets = Arc::new(SecretStore::new_in_memory(Arc::clone(&db), true));
            let bus = Arc::new(EventBus::with_redaction(Arc::clone(&db), 3, true));
            let mcp_store = Arc::new(
                McpStore::load_or_migrate(PathBuf::from(&cfg.daemon.mcp_config_path), &[])
                    .unwrap()
                    .with_secrets(Arc::clone(&secrets)),
            );
            let kb =
                Arc::new(KnowledgeBase::open(PathBuf::from(&cfg.daemon.knowledge_dir)).unwrap());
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
            (dir, rt)
        };

        let app = router().with_state(Arc::clone(&rt));

        // 1. No keys configured -> compute_voice_status reports empty realtime_providers
        let status_empty = compute_voice_status(&rt);
        assert!(status_empty.realtime_providers.is_empty());

        // 2. POST /api/voice/realtime/session with no keys -> 503 with turn_based fallback JSON
        let unconf_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/voice/realtime/session")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "provider": "auto" }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unconf_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let unconf_bytes = unconf_resp.into_body().collect().await.unwrap().to_bytes();
        let unconf_json: Value = serde_json::from_slice(&unconf_bytes).unwrap();
        assert_eq!(unconf_json["fallback"], "turn_based");
        assert_eq!(unconf_json["supported_providers"], json!(["openai", "gemini"]));
        assert!(!unconf_json["error"].as_str().unwrap_or("").is_empty());

        // 3. Invalid provider -> 400 BAD_REQUEST with fallback metadata
        let bad_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/voice/realtime/session")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "provider": "unsupported" }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

        // 4. Configure Gemini fallback key -> realtime_providers detects ["gemini"] and returns WS session
        let gemini_fb_env = rt.cfg.providers.gemini.api_key_env.clone();
        rt.secrets
            .set_secret(&gemini_fb_env, "AIzaSyTestRealtimeGeminiKey9999", "provider", "test")
            .unwrap();
        let status_gemini = compute_voice_status(&rt);
        assert_eq!(status_gemini.realtime_providers, vec!["gemini"]);

        let gem_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/voice/realtime/session")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "provider": "auto", "voice": "Kore" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(gem_resp.status(), StatusCode::OK);
        assert_eq!(
            gem_resp
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let gem_bytes = gem_resp.into_body().collect().await.unwrap().to_bytes();
        let gem_session: RealtimeSessionResponse = serde_json::from_slice(&gem_bytes).unwrap();
        assert_eq!(gem_session.provider, "gemini");
        assert_eq!(gem_session.transport, "websocket");
        assert_eq!(gem_session.model, DEFAULT_GEMINI_LIVE_MODEL);
        assert_eq!(gem_session.voice, "Kore");
        assert!(gem_session
            .ws_url
            .as_deref()
            .unwrap_or("")
            .starts_with("wss://"));
        assert_eq!(
            gem_session.api_key_ephemeral_token_or_ws_auth.as_deref(),
            Some("AIzaSyTestRealtimeGeminiKey9999")
        );
        assert_eq!(gem_session.tools.len(), ALLOWED_REALTIME_VOICE_TOOLS.len());
        assert!(!gem_session.instructions.is_empty());

        // 5. Configure OpenAI fallback key too -> realtime_providers detects ["openai", "gemini"]
        let openai_fb_env = rt.cfg.providers.openai_compat.api_key_env.clone();
        rt.secrets
            .set_secret(&openai_fb_env, "sk-test-realtime-openai-1234", "provider", "test")
            .unwrap();
        let status_both = compute_voice_status(&rt);
        assert_eq!(status_both.realtime_providers, vec!["openai", "gemini"]);

        crate::redact::set_runtime_secrets(Vec::new());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
