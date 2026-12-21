use crate::redact;
use crate::runtime::AgentRuntime;
use crate::secrets::SecretStore;
use anyhow::{anyhow, Context, Result};
use axum::extract::{DefaultBodyLimit, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::{STANDARD as BASE64_STANDARD, STANDARD_NO_PAD};
use base64::Engine;
use jarvis_core::config::VoiceConfig;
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
const GEMINI_TRANSCRIBE_PROMPT: &str =
    "Transcribe the spoken audio verbatim. Output only the transcription text with no commentary or quotes.";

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

    resolve_voice_status(
        &voice_cfg,
        azure_openai_available,
        local_whisper_available,
        openai_stt_available,
        gemini_stt_available,
        custom_openai_available,
    )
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
}
