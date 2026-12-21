use crate::redact;
use crate::runtime::AgentRuntime;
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
    pub local_whisper_available: bool,
    pub openai_stt_available: bool,
    pub gemini_stt_available: bool,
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

fn compute_voice_status(rt: &AgentRuntime) -> VoiceStatusResponse {
    let local_whisper_available = resolve_local_whisper(&rt.cfg.voice).is_some();
    let openai_stt_available = rt
        .secrets
        .is_configured(&rt.cfg.providers.openai_compat.api_key_env);
    let gemini_stt_available = rt.secrets.is_configured(&rt.cfg.providers.gemini.api_key_env);

    resolve_voice_status(
        &rt.cfg.voice,
        local_whisper_available,
        openai_stt_available,
        gemini_stt_available,
    )
}

fn resolve_voice_status(
    voice_cfg: &VoiceConfig,
    local_whisper_available: bool,
    openai_stt_available: bool,
    gemini_stt_available: bool,
) -> VoiceStatusResponse {
    let mut available_providers = Vec::new();
    if local_whisper_available {
        available_providers.push("local_whisper".to_string());
    }
    if openai_stt_available {
        available_providers.push("openai".to_string());
    }
    if gemini_stt_available {
        available_providers.push("gemini".to_string());
    }

    let configured = voice_cfg.stt_provider.trim().to_ascii_lowercase();
    let (active_provider, stt_available) = match configured.as_str() {
        "browser" => ("browser".to_string(), false),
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
        local_whisper_available,
        openai_stt_available,
        gemini_stt_available,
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

    let language = sanitize_language_hint(req.language.as_deref());
    let requested = req
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&rt.cfg.voice.stt_provider)
        .trim()
        .to_ascii_lowercase();

    let providers_to_try: Vec<&'static str> = match requested.as_str() {
        "auto" => {
            let mut list = Vec::new();
            if resolve_local_whisper(&rt.cfg.voice).is_some() {
                list.push("local_whisper");
            }
            if rt
                .secrets
                .is_configured(&rt.cfg.providers.openai_compat.api_key_env)
            {
                list.push("openai");
            }
            if rt.secrets.is_configured(&rt.cfg.providers.gemini.api_key_env) {
                list.push("gemini");
            }
            if list.is_empty() {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({
                        "error": "No backend STT provider is available (checked local_whisper, openai, gemini). Configure a Gemini or OpenAI API key in Settings -> Secrets, install whisper-cli with a model, or fall back to browser dictation."
                    })),
                )
                    .into_response();
            }
            list
        }
        "local_whisper" => vec!["local_whisper"],
        "openai" => vec!["openai"],
        "gemini" => vec!["gemini"],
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
                    "error": format!("Unsupported STT provider `{other}` (expected auto, local_whisper, openai, or gemini)")
                })),
            )
                .into_response();
        }
    };

    let mut errors: Vec<String> = Vec::new();
    for provider in providers_to_try {
        let attempt = match provider {
            "local_whisper" => {
                transcribe_with_local_whisper(&rt, &decoded, language.as_deref()).await
            }
            "openai" => transcribe_with_openai(&rt, &decoded, language.as_deref()).await,
            "gemini" => transcribe_with_gemini(&rt, &decoded, language.as_deref()).await,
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
    const MAX_LEN: usize = 400;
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
    let resolved = resolve_local_whisper(&rt.cfg.voice).ok_or_else(|| {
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

async fn transcribe_with_openai(
    rt: &AgentRuntime,
    audio: &DecodedAudio,
    language: Option<&str>,
) -> Result<String> {
    let key_env = &rt.cfg.providers.openai_compat.api_key_env;
    let api_key = rt.secrets.get_non_placeholder(key_env).ok_or_else(|| {
        anyhow!("missing OpenAI API key `{key_env}` — configure it in Settings -> Secrets")
    })?;

    let model = rt.cfg.voice.openai_stt_model.trim();
    let model = if model.is_empty() { "whisper-1" } else { model };

    let boundary = format!("----JarvisVoiceBoundary{}", Uuid::new_v4().simple());
    let body = build_openai_multipart_body(
        &boundary,
        &audio.bytes,
        &audio.clean_mime,
        audio.extension,
        model,
        language,
    );

    let endpoint = format!(
        "{}/audio/transcriptions",
        rt.cfg.providers.openai_compat.base_url.trim_end_matches('/')
    );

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
    let key_env = &rt.cfg.providers.gemini.api_key_env;
    let api_key = rt.secrets.get_non_placeholder(key_env).ok_or_else(|| {
        anyhow!("missing Gemini API key `{key_env}` — configure it in Settings -> Secrets")
    })?;

    let model = rt.cfg.voice.gemini_stt_model.trim();
    let model = if model.is_empty() {
        "gemini-2.5-flash"
    } else {
        model
    };

    let endpoint = format!(
        "{}/models/{}:generateContent",
        rt.cfg.providers.gemini.base_url.trim_end_matches('/'),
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

        // Auto mode: local_whisper -> openai -> gemini
        let s1 = resolve_voice_status(&cfg, true, true, true);
        assert!(s1.stt_available);
        assert_eq!(s1.active_provider, "local_whisper");
        assert_eq!(
            s1.available_providers,
            vec!["local_whisper", "openai", "gemini"]
        );
        assert!(s1.default_auto_send);
        assert!(s1.default_auto_speak);
        assert_eq!(s1.silence_timeout_ms, 1600);

        let s2 = resolve_voice_status(&cfg, false, true, true);
        assert!(s2.stt_available);
        assert_eq!(s2.active_provider, "openai");
        assert_eq!(s2.available_providers, vec!["openai", "gemini"]);

        let s3 = resolve_voice_status(&cfg, false, false, true);
        assert!(s3.stt_available);
        assert_eq!(s3.active_provider, "gemini");
        assert_eq!(s3.available_providers, vec!["gemini"]);

        let s4 = resolve_voice_status(&cfg, false, false, false);
        assert!(!s4.stt_available);
        assert_eq!(s4.active_provider, "browser");
        assert!(s4.available_providers.is_empty());

        // Explicit gemini when available
        cfg.stt_provider = "gemini".to_string();
        let s5 = resolve_voice_status(&cfg, true, true, true);
        assert!(s5.stt_available);
        assert_eq!(s5.active_provider, "gemini");

        // Explicit openai when unavailable falls back to browser
        cfg.stt_provider = "openai".to_string();
        let s6 = resolve_voice_status(&cfg, true, false, true);
        assert!(!s6.stt_available);
        assert_eq!(s6.active_provider, "browser");

        // Explicit browser disables backend STT even if keys exist
        cfg.stt_provider = "browser".to_string();
        let s7 = resolve_voice_status(&cfg, true, true, true);
        assert!(!s7.stt_available);
        assert_eq!(s7.active_provider, "browser");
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
