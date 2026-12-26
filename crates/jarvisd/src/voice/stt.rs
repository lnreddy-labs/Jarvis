use super::realtime::record_voice_usage;
use super::types::{
    azure_foundry_fallback_url, build_azure_transcription_url, build_openai_transcription_url,
    extract_azure_deployment_from_url, format_azure_http_error, is_azure_openai_available,
    is_custom_openai_available, is_gemini_voice_key_configured, is_openai_voice_key_configured,
    non_empty_or, resolve_gemini_voice_secret, resolve_openai_voice_secret, sanitize_error_text,
    AudioDecodeError, DecodedAudio, ResolvedWhisperCli, TempPathGuard, TranscribeRequest,
    TranscribeResponse, WhisperCliKind, GEMINI_TRANSCRIBE_PROMPT, MAX_AUDIO_BYTES,
    STT_REQUEST_TIMEOUT_SECS,
};
use crate::providers::{
    read_response_text_capped, send_with_retry, DEFAULT_MAX_HTTP_RETRIES, MAX_JSON_RESPONSE_BYTES,
};
use crate::redact;
use crate::state::AgentRuntime;
use anyhow::{anyhow, Context, Result};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use base64::engine::general_purpose::{STANDARD as BASE64_STANDARD, STANDARD_NO_PAD};
use base64::Engine;
use jarvis_core::config::VoiceConfig;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::process::Command;
use tracing::warn;
use uuid::Uuid;

/// Aggregate wall-clock deadline for `auto` STT provider fallback loops.
const STT_AUTO_AGGREGATE_DEADLINE_SECS: u64 = 75;

struct SttSuccess {
    text: String,
    model: String,
    billable: bool,
    input_tokens: u64,
    output_tokens: u64,
}

pub(super) async fn transcribe_audio(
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

    let aggregate_secs = if requested == "auto" {
        STT_AUTO_AGGREGATE_DEADLINE_SECS
    } else {
        STT_REQUEST_TIMEOUT_SECS
    };
    let deadline = started + Duration::from_secs(aggregate_secs);

    let mut errors: Vec<String> = Vec::new();
    for provider in providers_to_try {
        if Instant::now() >= deadline {
            errors.push(format!(
                "aggregate STT deadline ({aggregate_secs}s) exceeded before trying {provider}"
            ));
            break;
        }
        let attempt = match provider {
            "azure_openai" => {
                transcribe_with_azure_openai(&rt, &decoded, language.as_deref(), deadline).await
            }
            "local_whisper" => {
                transcribe_with_local_whisper(&rt, &decoded, language.as_deref(), deadline).await
            }
            "openai" => transcribe_with_openai(&rt, &decoded, language.as_deref(), deadline).await,
            "gemini" => transcribe_with_gemini(&rt, &decoded, language.as_deref(), deadline).await,
            "custom_openai" => {
                transcribe_with_custom_openai(&rt, &decoded, language.as_deref(), deadline).await
            }
            _ => continue,
        };

        match attempt {
            Ok(outcome) => {
                let duration_ms = started.elapsed().as_millis() as u64;
                if outcome.billable {
                    record_voice_usage(
                        &rt,
                        None,
                        "voice_stt",
                        &format!("voice:stt:{provider}:{}", outcome.model),
                        outcome.input_tokens,
                        outcome.output_tokens,
                        Some(duration_ms),
                    );
                }
                return (
                    StatusCode::OK,
                    Json(TranscribeResponse {
                        text: outcome.text,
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

pub(super) fn decode_audio_payload(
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

pub(super) fn resolve_local_whisper(cfg: &VoiceConfig) -> Option<ResolvedWhisperCli> {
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

fn stt_attempt_timeout(remaining: Option<Duration>) -> Duration {
    let max_per_req = Duration::from_secs(STT_REQUEST_TIMEOUT_SECS);
    remaining
        .map(|r| r.min(max_per_req).max(Duration::from_millis(100)))
        .unwrap_or(max_per_req)
}

async fn transcribe_with_local_whisper(
    rt: &AgentRuntime,
    audio: &DecodedAudio,
    language: Option<&str>,
    deadline: Instant,
) -> Result<SttSuccess> {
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

    let remaining = deadline.saturating_duration_since(Instant::now());
    let wait_budget = stt_attempt_timeout(Some(remaining));
    let output = tokio::time::timeout(wait_budget, cmd.output())
        .await
        .map_err(|_| anyhow!("local whisper timed out after {}s", wait_budget.as_secs()))?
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
    Ok(SttSuccess {
        text: transcript,
        model: "local_whisper".to_string(),
        billable: false,
        input_tokens: 0,
        output_tokens: 0,
    })
}

pub(super) fn clean_whisper_transcript(raw: &str) -> String {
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
    deadline: Instant,
) -> Result<SttSuccess> {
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
    let client = rt.providers.http_client();

    let mut attempted_url = endpoint.clone();
    let resp = send_with_retry(DEFAULT_MAX_HTTP_RETRIES, Some(deadline), |rem| {
        client
            .post(&attempted_url)
            .timeout(stt_attempt_timeout(rem))
            .header("api-key", api_key.trim())
            .header(reqwest::header::CONTENT_TYPE, &content_type)
            .body(body.clone())
    })
    .await
    .map_err(|err| {
        anyhow!(
            "Azure OpenAI STT request failed ({}): {}",
            sanitize_error_text(&attempted_url),
            sanitize_error_text(&err.to_string())
        )
    })?;

    let mut status = resp.status();
    let mut raw_text = if status.is_success() {
        read_response_text_capped(resp, MAX_JSON_RESPONSE_BYTES, "Azure OpenAI STT").await?
    } else {
        read_response_text_capped(resp, MAX_JSON_RESPONSE_BYTES, "Azure OpenAI STT error")
            .await
            .unwrap_or_default()
    };

    if status == reqwest::StatusCode::NOT_FOUND && Instant::now() < deadline {
        if let Some(fb_url) = fallback_url {
            warn!(
                primary_url = %sanitize_error_text(&attempted_url),
                fallback_url = %sanitize_error_text(&fb_url),
                "Azure AI Foundry endpoint returned 404; retrying via cognitiveservices.azure.com"
            );
            attempted_url = fb_url;
            let fb_resp = send_with_retry(DEFAULT_MAX_HTTP_RETRIES, Some(deadline), |rem| {
                client
                    .post(&attempted_url)
                    .timeout(stt_attempt_timeout(rem))
                    .header("api-key", api_key.trim())
                    .header(reqwest::header::CONTENT_TYPE, &content_type)
                    .body(body.clone())
            })
            .await
            .map_err(|err| {
                anyhow!(
                    "Azure OpenAI STT request failed ({}): {}",
                    sanitize_error_text(&attempted_url),
                    sanitize_error_text(&err.to_string())
                )
            })?;
            status = fb_resp.status();
            raw_text = if status.is_success() {
                read_response_text_capped(
                    fb_resp,
                    MAX_JSON_RESPONSE_BYTES,
                    "Azure OpenAI STT fallback",
                )
                .await?
            } else {
                read_response_text_capped(
                    fb_resp,
                    MAX_JSON_RESPONSE_BYTES,
                    "Azure OpenAI STT fallback error",
                )
                .await
                .unwrap_or_default()
            };
        }
    }

    if !status.is_success() {
        return Err(anyhow!(format_azure_http_error(
            status,
            &attempted_url,
            &raw_text
        )));
    }

    let text = serde_json::from_str::<Value>(&raw_text)
        .ok()
        .and_then(|parsed| {
            parsed
                .get("text")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
        })
        .unwrap_or_else(|| raw_text.trim().to_string());

    let est_input = ((audio.bytes.len() / 1024).max(1)) as u64;
    let est_output = text.split_whitespace().count() as u64;
    Ok(SttSuccess {
        text,
        model: deployment_model,
        billable: true,
        input_tokens: est_input,
        output_tokens: est_output,
    })
}

async fn transcribe_with_custom_openai(
    rt: &AgentRuntime,
    audio: &DecodedAudio,
    language: Option<&str>,
    deadline: Instant,
) -> Result<SttSuccess> {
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
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let auth_header = api_key.as_ref().map(|k| format!("Bearer {}", k.trim()));
    let client = rt.providers.http_client();

    let resp = send_with_retry(DEFAULT_MAX_HTTP_RETRIES, Some(deadline), |rem| {
        let mut req_builder = client
            .post(&endpoint)
            .timeout(stt_attempt_timeout(rem))
            .header(reqwest::header::CONTENT_TYPE, &content_type)
            .body(body.clone());
        if let Some(ref auth) = auth_header {
            req_builder = req_builder.header(reqwest::header::AUTHORIZATION, auth);
        }
        req_builder
    })
    .await
    .map_err(|err| {
        anyhow!(
            "Custom Voice STT request failed: {}",
            sanitize_error_text(&err.to_string())
        )
    })?;

    let status = resp.status();
    let raw_text = if status.is_success() {
        read_response_text_capped(resp, MAX_JSON_RESPONSE_BYTES, "Custom Voice STT").await?
    } else {
        read_response_text_capped(resp, MAX_JSON_RESPONSE_BYTES, "Custom Voice STT error")
            .await
            .unwrap_or_default()
    };
    if !status.is_success() {
        return Err(anyhow!(
            "Custom Voice STT API error ({status}): {}",
            sanitize_error_text(&raw_text)
        ));
    }

    let text = serde_json::from_str::<Value>(&raw_text)
        .ok()
        .and_then(|parsed| {
            parsed
                .get("text")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
        })
        .unwrap_or_else(|| raw_text.trim().to_string());

    let est_input = ((audio.bytes.len() / 1024).max(1)) as u64;
    let est_output = text.split_whitespace().count() as u64;
    Ok(SttSuccess {
        text,
        model: model.to_string(),
        billable: true,
        input_tokens: est_input,
        output_tokens: est_output,
    })
}

async fn transcribe_with_openai(
    rt: &AgentRuntime,
    audio: &DecodedAudio,
    language: Option<&str>,
    deadline: Instant,
) -> Result<SttSuccess> {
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
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let auth_header = format!("Bearer {}", api_key.trim());
    let client = rt.providers.http_client();

    let resp = send_with_retry(DEFAULT_MAX_HTTP_RETRIES, Some(deadline), |rem| {
        client
            .post(&endpoint)
            .timeout(stt_attempt_timeout(rem))
            .header(reqwest::header::AUTHORIZATION, &auth_header)
            .header(reqwest::header::CONTENT_TYPE, &content_type)
            .body(body.clone())
    })
    .await
    .map_err(|err| {
        anyhow!(
            "OpenAI STT request failed: {}",
            sanitize_error_text(&err.to_string())
        )
    })?;

    let status = resp.status();
    let raw_text = if status.is_success() {
        read_response_text_capped(resp, MAX_JSON_RESPONSE_BYTES, "OpenAI STT").await?
    } else {
        read_response_text_capped(resp, MAX_JSON_RESPONSE_BYTES, "OpenAI STT error")
            .await
            .unwrap_or_default()
    };
    if !status.is_success() {
        return Err(anyhow!(
            "OpenAI STT API error ({status}): {}",
            sanitize_error_text(&raw_text)
        ));
    }

    let text = serde_json::from_str::<Value>(&raw_text)
        .ok()
        .and_then(|parsed| {
            parsed
                .get("text")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
        })
        .unwrap_or_else(|| raw_text.trim().to_string());

    let est_input = ((audio.bytes.len() / 1024).max(1)) as u64;
    let est_output = text.split_whitespace().count() as u64;
    Ok(SttSuccess {
        text,
        model: model.to_string(),
        billable: true,
        input_tokens: est_input,
        output_tokens: est_output,
    })
}

async fn transcribe_with_gemini(
    rt: &AgentRuntime,
    audio: &DecodedAudio,
    language: Option<&str>,
    deadline: Instant,
) -> Result<SttSuccess> {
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

    let client = rt.providers.http_client();
    let resp = send_with_retry(DEFAULT_MAX_HTTP_RETRIES, Some(deadline), |rem| {
        client
            .post(&endpoint)
            .timeout(stt_attempt_timeout(rem))
            .header("x-goog-api-key", api_key.trim())
            .json(&body)
    })
    .await
    .map_err(|err| {
        anyhow!(
            "Gemini STT request failed: {}",
            sanitize_error_text(&err.to_string())
        )
    })?;

    let status = resp.status();
    let raw_text = if status.is_success() {
        read_response_text_capped(resp, MAX_JSON_RESPONSE_BYTES, "Gemini STT").await?
    } else {
        read_response_text_capped(resp, MAX_JSON_RESPONSE_BYTES, "Gemini STT error")
            .await
            .unwrap_or_default()
    };
    if !status.is_success() {
        return Err(anyhow!(
            "Gemini STT API error ({status}): {}",
            sanitize_error_text(&raw_text)
        ));
    }

    let parsed: Value =
        serde_json::from_str(&raw_text).context("failed to parse Gemini STT JSON response")?;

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

    let text = chunks.join(" ").trim().to_string();
    let input_tokens = parsed
        .pointer("/usageMetadata/promptTokenCount")
        .and_then(|v| v.as_u64())
        .unwrap_or_else(|| ((audio.bytes.len() / 1024).max(1)) as u64);
    let output_tokens = parsed
        .pointer("/usageMetadata/candidatesTokenCount")
        .and_then(|v| v.as_u64())
        .unwrap_or_else(|| text.split_whitespace().count() as u64);

    Ok(SttSuccess {
        text,
        model: model.to_string(),
        billable: true,
        input_tokens,
        output_tokens,
    })
}
