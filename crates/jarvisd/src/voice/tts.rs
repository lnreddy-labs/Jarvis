use super::types::{
    azure_foundry_fallback_url, extract_azure_deployment_from_url, is_azure_openai_available,
    is_custom_openai_available, is_openai_voice_key_configured, non_empty_or,
    normalize_azure_resource_root, resolve_azure_api_version, resolve_openai_voice_secret,
    sanitize_error_text, SpeakRequest, DEFAULT_CUSTOM_TTS_MODEL, DEFAULT_OPENAI_TTS_MODEL,
    DEFAULT_TTS_VOICE, FALLBACK_OPENAI_TTS_MODEL, MAX_TTS_TEXT_CHARS, TTS_REQUEST_TIMEOUT_SECS,
};
use crate::redact;
use crate::state::AgentRuntime;
use anyhow::{anyhow, Context, Result};
use axum::extract::State;
use axum::http::{header, HeaderName, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use reqwest::Client;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tracing::warn;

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

    let dep = deployment.trim().trim_matches('/').to_string();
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

pub(super) async fn speak_text(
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
