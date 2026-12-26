use crate::redact;
use crate::secrets::SecretStore;
use crate::state::AgentRuntime;
use anyhow::{anyhow, Result};
use axum::extract::State;
use axum::response::IntoResponse;
use axum::Json;
use jarvis_core::config::VoiceConfig;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

/// Maximum allowed decoded audio size for `POST /api/voice/transcribe` (15 MB).
pub const MAX_AUDIO_BYTES: usize = 15 * 1024 * 1024;

/// Maximum JSON request body size for `POST /api/voice/transcribe`
/// (~20 MB for 15 MB base64-encoded audio plus generous JSON envelope overhead).
pub(super) const MAX_TRANSCRIBE_BODY_BYTES: usize = 22 * 1024 * 1024;

pub(super) const STT_REQUEST_TIMEOUT_SECS: u64 = 60;
pub(super) const TTS_REQUEST_TIMEOUT_SECS: u64 = 30;
pub(super) const GEMINI_TRANSCRIBE_PROMPT: &str =
    "Transcribe the spoken audio verbatim. Output only the transcription text with no commentary or quotes.";

/// Maximum characters accepted for a single `POST /api/voice/speak` chunk.
pub const MAX_TTS_TEXT_CHARS: usize = 4096;

pub(super) const DEFAULT_TTS_VOICE: &str = "nova";
pub(super) const DEFAULT_OPENAI_TTS_MODEL: &str = "gpt-4o-mini-tts";
pub(super) const FALLBACK_OPENAI_TTS_MODEL: &str = "tts-1";
pub(super) const DEFAULT_CUSTOM_TTS_MODEL: &str = "tts-1";

pub(super) const REALTIME_SESSION_TIMEOUT_SECS: u64 = 20;
pub const DEFAULT_OPENAI_REALTIME_MODEL: &str = "gpt-4o-realtime-preview";
pub const DEFAULT_OPENAI_REALTIME_VOICE: &str = "verse";
pub const DEFAULT_GEMINI_LIVE_MODEL: &str = "gemini-2.5-flash-native-audio-preview-12-2025";
pub const DEFAULT_GEMINI_LIVE_VOICE: &str = "Aoede";

pub(super) const SUPPORTED_OPENAI_REALTIME_VOICES: &[&str] = &[
    "alloy", "ash", "ballad", "coral", "echo", "sage", "shimmer", "verse", "marin", "cedar",
];

pub(super) const SUPPORTED_GEMINI_LIVE_VOICES: &[&str] = &[
    "Puck", "Charon", "Kore", "Fenrir", "Aoede", "Leda", "Orus", "Zephyr",
];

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

const DEFAULT_AZURE_VOICE_API_VERSION: &str = "2025-03-01-preview";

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
    #[serde(default)]
    pub thread_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RealtimeTranscriptRequest {
    pub thread_id: String,
    pub role: String,
    pub text: String,
    #[serde(default)]
    pub provider: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RealtimeTranscriptResponse {
    pub ok: bool,
    pub message: jarvis_core::MessageRecord,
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
pub(super) enum WhisperCliKind {
    WhisperCpp,
    PythonWhisper,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResolvedWhisperCli {
    pub(super) binary: PathBuf,
    pub(super) kind: WhisperCliKind,
    pub(super) model_path: Option<PathBuf>,
}

pub(super) struct DecodedAudio {
    pub(super) bytes: Vec<u8>,
    pub(super) clean_base64: String,
    pub(super) clean_mime: String,
    pub(super) extension: &'static str,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum AudioDecodeError {
    BadRequest(String),
    PayloadTooLarge(String),
}

pub(super) struct TempPathGuard {
    path: PathBuf,
    is_dir: bool,
}

impl TempPathGuard {
    pub(super) fn file(path: PathBuf) -> Self {
        Self {
            path,
            is_dir: false,
        }
    }

    pub(super) fn dir(path: PathBuf) -> Self {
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

pub(super) async fn voice_status(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    let status = compute_voice_status(&rt);
    Json(status)
}

pub(super) fn non_empty_or<'a>(raw: &'a str, fallback: &'a str) -> &'a str {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        fallback
    } else {
        trimmed
    }
}

pub(super) fn sanitize_error_text(raw: &str) -> String {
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

pub(super) fn extract_azure_deployment_from_url(endpoint: &str) -> Option<String> {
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

pub(super) fn resolve_azure_api_version<'a>(api_version: &'a str, effective_deployment: &str) -> &'a str {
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

pub(super) fn normalize_azure_resource_root(base_part: &str) -> &str {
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

pub(super) fn format_azure_http_error(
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

pub(super) fn is_azure_openai_available(rt: &AgentRuntime, voice: &VoiceConfig) -> bool {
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

pub(super) fn is_custom_openai_available(rt: &AgentRuntime, voice: &VoiceConfig) -> bool {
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
    let local_whisper_available = super::stt::resolve_local_whisper(&voice_cfg).is_some();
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

pub(super) fn resolve_voice_status(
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
