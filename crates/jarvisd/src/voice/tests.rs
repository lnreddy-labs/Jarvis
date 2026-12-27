use super::realtime::{
    build_realtime_voice_instructions, sanitize_gemini_live_voice, sanitize_openai_realtime_voice,
};
use super::stt::{clean_whisper_transcript, decode_audio_payload};
use super::types::{
    extract_azure_deployment_from_url, format_azure_http_error, is_azure_openai_available,
    resolve_voice_status, sanitize_error_text, AudioDecodeError,
};
use super::*;
use crate::redact;
use crate::secrets::SecretStore;
use crate::state::AgentRuntime;
use axum::http::{header, StatusCode};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use jarvis_core::config::VoiceConfig;
use jarvis_core::{
    AgentDefinition, AgentFrontmatter, AgentPermissions, AutonomyTier, MissionBudget, MissionMode,
    MissionSource, MissionStatus, PersonalityProfile, TriggerSpec, VoiceProfile,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use uuid::Uuid;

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
    assert!(
        build_azure_transcription_url("https://my-voice.openai.azure.com", "", "2024-06-01")
            .is_err()
    );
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
        build_azure_transcription_url("https://my-voice.openai.azure.com", "whisper", "").unwrap(),
        "https://my-voice.openai.azure.com/openai/deployments/whisper/audio/transcriptions?api-version=2025-03-01-preview"
    );

    // Fallback URL conversion: only *.services.ai.azure.com is rewritten to *.cognitiveservices.azure.com
    assert_eq!(
        azure_foundry_fallback_url(expected_foundry).as_deref(),
        Some("https://my-foundry.cognitiveservices.azure.com/openai/deployments/gpt-4o-mini-transcribe/audio/transcriptions?api-version=2025-03-01-preview")
    );
    assert_eq!(
        azure_foundry_fallback_url(
            "https://MY-FOUNDRY.SERVICES.AI.AZURE.COM/openai/v1/audio/transcriptions"
        )
        .as_deref(),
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
    assert_eq!(azure_foundry_fallback_url(full_foundry_uri), None);
    assert_eq!(
        azure_foundry_fallback_url("https://api.custom-gateway.example.com/services.ai.azure.com/openai/deployments/whisper/audio/transcriptions"),
        None
    );
    assert_eq!(
        azure_foundry_fallback_url(
            "https://my-apim.azure-api.net/openai/deployments/whisper/audio/transcriptions"
        ),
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
        build_openai_transcription_url("https://api.groq.com/openai/v1/audio/transcriptions")
            .unwrap(),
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
    let raw =
        "Upstream error with Authorization: Bearer sk-1234567890abcdef and AIzaSyDummyKey123456";
    let sanitized = sanitize_error_text(raw);
    assert!(!sanitized.contains("sk-1234567890abcdef"));
    assert!(!sanitized.contains("AIzaSyDummyKey123456"));
    assert!(sanitized.contains(redact::REDACTED));
}

fn make_voice_test_runtime() -> (PathBuf, Arc<AgentRuntime>) {
    make_voice_test_runtime_with_profiles(None, None)
}

fn make_voice_test_runtime_with_profiles(
    personality: Option<PersonalityProfile>,
    voice: Option<VoiceProfile>,
) -> (PathBuf, Arc<AgentRuntime>) {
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
    cfg.providers.openai_compat.api_key_env = format!("VOICE_P5_OPENAI_FB_{suffix}");
    cfg.providers.gemini.api_key_env = format!("VOICE_P5_GEMINI_FB_{suffix}");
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
            skills: Vec::new(),
            disabled_skills: Vec::new(),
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
            personality,
            voice,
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
        build_azure_speech_url(
            "https://my-voice.openai.azure.com",
            "tts",
            "2025-03-01-preview"
        )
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
    assert_eq!(
        unconf_json["supported_providers"],
        json!(["openai", "gemini"])
    );
    assert!(!unconf_json["error"].as_str().unwrap_or("").is_empty());

    // 3. Invalid provider -> 400 BAD_REQUEST with fallback metadata
    let bad_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/voice/realtime/session")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "provider": "unsupported" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

    // 4. Configure Gemini fallback key -> realtime_providers detects ["gemini"] and returns WS session
    let gemini_fb_env = rt.cfg.providers.gemini.api_key_env.clone();
    rt.secrets
        .set_secret(
            &gemini_fb_env,
            "AIzaSyTestRealtimeGeminiKey9999",
            "provider",
            "test",
        )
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
    let gem_raw = String::from_utf8_lossy(&gem_bytes);
    assert!(
        !gem_raw.contains("AIzaSyTestRealtimeGeminiKey9999"),
        "SEC-01: Gemini API key must NEVER appear in /api/voice/realtime/session response"
    );
    let gem_session: RealtimeSessionResponse = serde_json::from_slice(&gem_bytes).unwrap();
    assert_eq!(gem_session.provider, "gemini");
    assert_eq!(gem_session.transport, "websocket");
    assert_eq!(gem_session.model, DEFAULT_GEMINI_LIVE_MODEL);
    assert_eq!(gem_session.voice, "Kore");
    assert_eq!(gem_session.ws_url.as_deref(), Some(GEMINI_LIVE_WS_PROXY_PATH));
    assert_eq!(gem_session.api_key_ephemeral_token_or_ws_auth, None);
    assert_eq!(gem_session.tools.len(), ALLOWED_REALTIME_VOICE_TOOLS.len());
    assert!(!gem_session.instructions.is_empty());

    // 5. Configure OpenAI fallback key too -> realtime_providers detects ["openai", "gemini"]
    let openai_fb_env = rt.cfg.providers.openai_compat.api_key_env.clone();
    rt.secrets
        .set_secret(
            &openai_fb_env,
            "sk-test-realtime-openai-1234",
            "provider",
            "test",
        )
        .unwrap();
    let status_both = compute_voice_status(&rt);
    assert_eq!(status_both.realtime_providers, vec!["openai", "gemini"]);

    crate::redact::set_runtime_secrets(Vec::new());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn realtime_instructions_pick_up_jarvis_personality_and_voice_profile() {
    use axum::body::Body;
    use axum::http::{Method, Request};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let personality = PersonalityProfile {
        tone: Some("razor-sharp executive".to_string()),
        style: Some("crisp operational summaries".to_string()),
        conciseness: Some("two sentences max".to_string()),
        traits: vec!["composed".to_string(), "proactive".to_string()],
        guardrails: vec!["Never fabricate approval state".to_string()],
    };
    let voice = VoiceProfile {
        persona: Some(
            "You are Jarvis Prime, the user's dedicated voice Chief of Staff.".to_string(),
        ),
        speaking_style: Some("Speak naturally and never read UUIDs aloud.".to_string()),
        brevity: Some("1 to 2 spoken sentences by default.".to_string()),
        realtime_instructions: Some(
            "Always call mission_briefing before quoting mission counts.".to_string(),
        ),
        preferred_voice: Some("Kore".to_string()),
    };

    let (dir, rt) = make_voice_test_runtime_with_profiles(Some(personality), Some(voice));

    // Direct helper picks up Jarvis's structured personality + voice profile dynamically
    let instructions = build_realtime_voice_instructions(&rt, None).await;
    assert!(instructions.contains("You are Jarvis Prime, the user's dedicated voice Chief of Staff."));
    assert!(instructions.contains("Tone: razor-sharp executive."));
    assert!(instructions.contains("Style: crisp operational summaries."));
    assert!(instructions.contains("Conciseness: two sentences max."));
    assert!(instructions.contains("Traits: composed, proactive."));
    assert!(instructions.contains("Guardrails: Never fabricate approval state."));
    assert!(instructions.contains("Speaking style: Speak naturally and never read UUIDs aloud."));
    assert!(instructions.contains("Brevity: 1 to 2 spoken sentences by default."));
    assert!(instructions.contains("Always call mission_briefing before quoting mission counts."));

    // Realtime session endpoint uses those dynamic instructions and picks up preferred_voice when omitted
    let gemini_fb_env = rt.cfg.providers.gemini.api_key_env.clone();
    rt.secrets
        .set_secret(
            &gemini_fb_env,
            "AIzaSyTestProfileVoiceGemini1234",
            "provider",
            "test",
        )
        .unwrap();

    let app = router().with_state(Arc::clone(&rt));
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/voice/realtime/session")
                .header("content-type", "application/json")
                .body(Body::from(json!({ "provider": "gemini" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let body_str = String::from_utf8_lossy(&body);
    assert!(!body_str.contains("AIzaSyTestProfileVoiceGemini1234"));
    let session: RealtimeSessionResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(session.voice, "Kore");
    assert_eq!(session.ws_url.as_deref(), Some(GEMINI_LIVE_WS_PROXY_PATH));
    assert!(session.api_key_ephemeral_token_or_ws_auth.is_none());
    assert!(session
        .instructions
        .contains("You are Jarvis Prime, the user's dedicated voice Chief of Staff."));
    assert!(session
        .instructions
        .contains("Always call mission_briefing before quoting mission counts."));

    // Minimal fallback when no Jarvis agent or profile is present
    let fallback = resolve_base_realtime_voice_instructions(None);
    assert!(fallback.contains("Jarvis"));
    assert!(fallback.contains("decide_approval"));

    crate::redact::set_runtime_secrets(Vec::new());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn realtime_instructions_compose_from_repo_jarvis_agent_md() {
    let jarvis_md = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("agents")
        .join("jarvis")
        .join("AGENT.md");
    if !jarvis_md.exists() {
        return;
    }
    let def = AgentDefinition::from_markdown_file(&jarvis_md)
        .expect("load repo agents/jarvis/AGENT.md");
    let composed = resolve_base_realtime_voice_instructions(Some(&def));
    assert!(composed.contains("Chief of Staff"));
    assert!(composed.contains("Tone: calm, sharp, executive."));
    assert!(composed.contains("Traits: composed, proactive, precise."));
    assert!(composed.contains("mission_briefing"));
    assert!(composed.contains("decide_approval"));
}

#[tokio::test]
async fn sec01_gemini_realtime_session_never_exposes_voice_gemini_api_key() {
    use axum::body::Body;
    use axum::http::{Method, Request};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let (dir, rt) = make_voice_test_runtime();
    let voice_gemini_env = rt.voice_config().gemini_api_key_env;
    let secret_val = "AIzaSySuperSecretVoiceGeminiKey8888";
    rt.secrets
        .set_secret(&voice_gemini_env, secret_val, "voice", "test")
        .unwrap();

    let app = router().with_state(Arc::clone(&rt));
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/voice/realtime/session")
                .header("content-type", "application/json")
                .body(Body::from(json!({ "provider": "gemini" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let raw = resp.into_body().collect().await.unwrap().to_bytes();
    let raw_str = String::from_utf8_lossy(&raw);
    assert!(
        !raw_str.contains(secret_val),
        "SEC-01 regression: raw VOICE_GEMINI_API_KEY leaked in realtime session response: {raw_str}"
    );
    assert!(
        !raw_str.contains("?key="),
        "SEC-01 regression: raw ?key= query leaked in realtime session response"
    );

    let session: RealtimeSessionResponse = serde_json::from_slice(&raw).unwrap();
    assert_eq!(session.provider, "gemini");
    assert_eq!(session.transport, "websocket");
    assert_eq!(session.ws_url.as_deref(), Some(GEMINI_LIVE_WS_PROXY_PATH));
    assert_eq!(session.api_key_ephemeral_token_or_ws_auth, None);

    crate::redact::set_runtime_secrets(Vec::new());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn voc01_realtime_session_injects_thread_context_and_respects_enterprise_zone_isolation() {
    use axum::body::Body;
    use axum::http::{Method, Request};
    use http_body_util::BodyExt;
    use jarvis_core::{
        ContextZone, MemoryCategory, MemoryVisibility, UpsertContinuityMemory,
    };
    use tower::ServiceExt;

    let (dir, rt) = make_voice_test_runtime();
    let voice_gemini_env = rt.voice_config().gemini_api_key_env;
    rt.secrets
        .set_secret(
            &voice_gemini_env,
            "AIzaSyVoc01TestGeminiKey1234",
            "voice",
            "test",
        )
        .unwrap();

    // Configure Enterprise default zone for this workspace
    {
        let mut mem_cfg = rt.live_memory.write().unwrap();
        mem_cfg.continuity.enabled = true;
        mem_cfg.continuity.default_zone = "enterprise".to_string();
    }

    // Seed one Personal Goal memory and one Enterprise Goal memory so both would render
    // as SpokenExecutive open loops if zone isolation were violated.
    rt.continuity
        .remember(UpsertContinuityMemory {
            category: MemoryCategory::Goal,
            subtype: "milestone".to_string(),
            zone: ContextZone::Personal,
            scope: "global".to_string(),
            visibility: Some(MemoryVisibility::Orchestrator),
            title: "Personal dentist appointment".to_string(),
            content: "PERSONAL_ONLY_DENTIST_SECRET_42".to_string(),
            tags: vec!["personal".to_string()],
            structured: None,
            pinned: Some(true),
            confidence: Some(1.0),
            salience: Some(1.0),
            due_at: None,
            source_kind: None,
            source_thread_id: None,
            source_run_id: None,
            source_mission_id: None,
            wiki_path: None,
            supersedes_id: None,
        })
        .await
        .unwrap();

    rt.continuity
        .remember(UpsertContinuityMemory {
            category: MemoryCategory::Goal,
            subtype: "milestone".to_string(),
            zone: ContextZone::Enterprise,
            scope: "global".to_string(),
            visibility: Some(MemoryVisibility::Orchestrator),
            title: "Enterprise Q4 release readiness".to_string(),
            content: "ENTERPRISE_Q4_RELEASE_CHECKLIST_99".to_string(),
            tags: vec!["release".to_string()],
            structured: None,
            pinned: Some(true),
            confidence: Some(1.0),
            salience: Some(1.0),
            due_at: None,
            source_kind: None,
            source_thread_id: None,
            source_run_id: None,
            source_mission_id: None,
            wiki_path: None,
            supersedes_id: None,
        })
        .await
        .unwrap();

    let thread = rt
        .db
        .create_thread("jarvis", "Enterprise voice planning")
        .unwrap();

    // Append 8 messages so only the last 6 are included, plus an embedded secret to verify redaction
    rt.db
        .append_message(&thread.id, "user", "OLD_TURN_ONE_SHOULD_BE_DROPPED", None, None)
        .unwrap();
    rt.db
        .append_message(&thread.id, "assistant", "OLD_TURN_TWO_SHOULD_BE_DROPPED", None, None)
        .unwrap();
    rt.db
        .append_message(&thread.id, "user", "Turn 3: Check Q4 release blockers.", None, None)
        .unwrap();
    rt.db
        .append_message(&thread.id, "assistant", "Turn 4: Two CI checks are pending.", None, None)
        .unwrap();
    rt.db
        .append_message(&thread.id, "user", "Turn 5: Rotate key sk-1234567890abcdef123456 today.", None, None)
        .unwrap();
    rt.db
        .append_message(&thread.id, "assistant", "Turn 6: Scheduled key rotation.", None, None)
        .unwrap();
    rt.db
        .append_message(&thread.id, "user", "Turn 7: Summarize launch sign-off.", None, None)
        .unwrap();
    rt.db
        .append_message(&thread.id, "assistant", "Turn 8: Ready pending security review.", None, None)
        .unwrap();

    let app = router().with_state(Arc::clone(&rt));
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/voice/realtime/session")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "provider": "gemini",
                        "thread_id": thread.id,
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let raw = resp.into_body().collect().await.unwrap().to_bytes();
    let session: RealtimeSessionResponse = serde_json::from_slice(&raw).unwrap();

    // Recent 6 turns included, oldest 2 excluded, secret redacted
    assert!(session.instructions.contains("Turn 3: Check Q4 release blockers."));
    assert!(session.instructions.contains("Turn 8: Ready pending security review."));
    assert!(!session.instructions.contains("OLD_TURN_ONE_SHOULD_BE_DROPPED"));
    assert!(!session.instructions.contains("OLD_TURN_TWO_SHOULD_BE_DROPPED"));
    assert!(!session.instructions.contains("sk-1234567890abcdef123456"));
    assert!(session.instructions.contains(redact::REDACTED));

    // Enterprise zone isolation: Enterprise memory allowed, Personal memory strictly excluded
    assert!(
        session.instructions.contains("Enterprise Q4 release readiness"),
        "expected Enterprise memory in voice instructions: {}",
        session.instructions
    );
    assert!(
        !session.instructions.contains("Personal dentist appointment")
            && !session.instructions.contains("PERSONAL_ONLY_DENTIST_SECRET_42"),
        "Enterprise voice session must NOT leak Personal memories: {}",
        session.instructions
    );

    crate::redact::set_runtime_secrets(Vec::new());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn voc01_realtime_transcript_persists_message_and_publishes_message_posted() {
    use axum::body::Body;
    use axum::http::{Method, Request};
    use http_body_util::BodyExt;
    use jarvis_core::EventKind;
    use tower::ServiceExt;

    let (dir, rt) = make_voice_test_runtime();
    let thread = rt
        .db
        .create_thread("jarvis", "Realtime transcript thread")
        .unwrap();
    let mut bus_rx = rt.bus.subscribe_durable();
    let app = router().with_state(Arc::clone(&rt));

    // 1. Validation failures
    for (payload, expected_status) in [
        (
            json!({ "thread_id": "", "role": "user", "text": "hello" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "thread_id": thread.id, "role": "system", "text": "hello" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "thread_id": thread.id, "role": "user", "text": "   " }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "thread_id": "nonexistent-thread-id", "role": "user", "text": "hello" }),
            StatusCode::NOT_FOUND,
        ),
    ] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/voice/realtime/transcript")
                    .header("content-type", "application/json")
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), expected_status);
    }

    // 2. Persist finalized user turn (with secret redaction)
    let user_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/voice/realtime/transcript")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "thread_id": thread.id,
                        "role": "user",
                        "text": "Please verify token sk-1234567890abcdef123456 before launch.",
                        "provider": "gemini"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(user_resp.status(), StatusCode::CREATED);
    let user_bytes = user_resp.into_body().collect().await.unwrap().to_bytes();
    let user_parsed: RealtimeTranscriptResponse = serde_json::from_slice(&user_bytes).unwrap();
    assert!(user_parsed.ok);
    assert_eq!(user_parsed.message.role, "user");
    assert_eq!(user_parsed.message.thread_id, thread.id);
    assert!(!user_parsed.message.content.contains("sk-1234567890abcdef123456"));
    assert!(user_parsed.message.content.contains(redact::REDACTED));

    let evt1 = bus_rx.recv().await.expect("expected MessagePosted event for user turn");
    assert_eq!(evt1.kind, EventKind::MessagePosted);
    assert_eq!(evt1.thread_id.as_deref(), Some(thread.id.as_str()));
    assert_eq!(
        evt1.payload.pointer("/message/id").and_then(|v| v.as_str()),
        Some(user_parsed.message.id.as_str())
    );

    // 3. Persist finalized assistant turn
    let asst_resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/voice/realtime/transcript")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "thread_id": thread.id,
                        "role": "assistant",
                        "text": "All launch checks look green and no approvals are pending.",
                        "provider": "gemini"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(asst_resp.status(), StatusCode::CREATED);
    let asst_bytes = asst_resp.into_body().collect().await.unwrap().to_bytes();
    let asst_parsed: RealtimeTranscriptResponse = serde_json::from_slice(&asst_bytes).unwrap();
    assert!(asst_parsed.ok);
    assert_eq!(asst_parsed.message.role, "assistant");
    assert_eq!(asst_parsed.message.agent_id.as_deref(), Some("jarvis"));

    let evt2 = bus_rx
        .recv()
        .await
        .expect("expected MessagePosted event for assistant turn");
    assert_eq!(evt2.kind, EventKind::MessagePosted);
    assert_eq!(evt2.thread_id.as_deref(), Some(thread.id.as_str()));

    let stored = rt.db.list_messages(&thread.id, 10).unwrap();
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0].role, "user");
    assert_eq!(stored[1].role, "assistant");
    assert_eq!(
        stored[1].content,
        "All launch checks look green and no approvals are pending."
    );

    crate::redact::set_runtime_secrets(Vec::new());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn realtime_session_auto_falls_back_from_failing_openai_to_gemini_and_records_usage() {
    use axum::body::Body;
    use axum::http::{Method, Request};
    use axum::routing::post;
    use axum::Router;
    use http_body_util::BodyExt;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;
    use tower::ServiceExt;

    let (dir, rt) = make_voice_test_runtime();

    let openai_hits = Arc::new(AtomicUsize::new(0));
    let stub = Router::new().route(
        "/v1/realtime/sessions",
        post({
            let hits = Arc::clone(&openai_hits);
            move || {
                let hits = Arc::clone(&hits);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::BAD_REQUEST, "openai realtime unavailable")
                }
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, stub).await;
    });

    {
        let mut vc = rt.live_voice.write().unwrap();
        vc.openai_base_url = format!("http://{addr}/v1");
        vc.stt_provider = "openai".to_string();
    }

    let openai_env = rt.voice_config().openai_api_key_env;
    let gemini_env = rt.voice_config().gemini_api_key_env;
    rt.secrets
        .set_secret(&openai_env, "sk-voice-openai-fail-1234", "voice", "test")
        .unwrap();
    rt.secrets
        .set_secret(&gemini_env, "AIzaVoiceGeminiFallback1234", "voice", "test")
        .unwrap();

    let before_usage = rt.db.get_global_usage("all", &HashMap::new()).unwrap();
    let app = router().with_state(Arc::clone(&rt));
    let resp = app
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

    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(openai_hits.load(Ordering::SeqCst), 1);

    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let session: RealtimeSessionResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(session.provider, "gemini");
    assert_eq!(session.transport, "websocket");
    assert_eq!(session.ws_url.as_deref(), Some(GEMINI_LIVE_WS_PROXY_PATH));

    let after_usage = rt.db.get_global_usage("all", &HashMap::new()).unwrap();
    assert_eq!(after_usage.summary.calls, before_usage.summary.calls + 1);

    server.abort();
    crate::redact::set_runtime_secrets(Vec::new());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn realtime_decide_approval_enforces_once_scope_and_blocks_high_critical_risk_over_voice() {
    use axum::body::Body;
    use axum::http::{Method, Request};
    use http_body_util::BodyExt;
    use jarvis_core::{ActionCategory, ApprovalStatus, RiskLevel};
    use tower::ServiceExt;

    let (dir, rt) = make_voice_test_runtime();
    let thread = rt.db.create_thread("jarvis", "Voice approval test").unwrap();
    let run = rt
        .db
        .create_run("jarvis", &thread.id, &Uuid::new_v4().to_string(), "chat")
        .unwrap();

    let low_id = Uuid::new_v4().to_string();
    rt.db
        .create_approval_full(
            &low_id,
            &run.id,
            &thread.id,
            "jarvis",
            "read_file",
            json!({ "path": "README.md" }),
            "Read README",
            Some(RiskLevel::Low),
            Some(ActionCategory::Read),
        )
        .unwrap();

    let high_id = Uuid::new_v4().to_string();
    rt.db
        .create_approval_full(
            &high_id,
            &run.id,
            &thread.id,
            "jarvis",
            "powershell",
            json!({ "command": "rm -rf build" }),
            "Delete build folder",
            Some(RiskLevel::High),
            Some(ActionCategory::ShellExec),
        )
        .unwrap();

    let app = router().with_state(Arc::clone(&rt));

    // 1. scope: "session" must be rejected with 403 Forbidden
    let session_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/voice/realtime/tool-call")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "tool": "decide_approval",
                        "arguments": {
                            "approval_id": low_id,
                            "approved": true,
                            "scope": "session"
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(session_resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        rt.db.get_approval(&low_id).unwrap().unwrap().status,
        ApprovalStatus::Pending
    );

    // 2. High risk approval with approved: true must be rejected with 403 Forbidden
    let high_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/voice/realtime/tool-call")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "tool": "decide_approval",
                        "arguments": {
                            "approval_id": high_id,
                            "approved": true,
                            "scope": "once"
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(high_resp.status(), StatusCode::FORBIDDEN);
    let high_body = high_resp.into_body().collect().await.unwrap().to_bytes();
    let high_parsed: RealtimeVoiceToolCallResponse = serde_json::from_slice(&high_body).unwrap();
    assert!(!high_parsed.ok);
    assert!(high_parsed
        .error
        .as_deref()
        .unwrap_or("")
        .contains("UI or Telegram"));
    assert_eq!(
        rt.db.get_approval(&high_id).unwrap().unwrap().status,
        ApprovalStatus::Pending
    );

    // 3. Rejecting a High risk approval over voice (approved: false) is allowed (fail-closed)
    let high_reject = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/voice/realtime/tool-call")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "tool": "decide_approval",
                        "arguments": {
                            "approval_id": high_id,
                            "approved": false,
                            "scope": "once"
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(high_reject.status(), StatusCode::OK);
    assert_eq!(
        rt.db.get_approval(&high_id).unwrap().unwrap().status,
        ApprovalStatus::Rejected
    );

    // 4. Approving a Low risk approval with scope: "once" succeeds
    let low_ok = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/voice/realtime/tool-call")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "tool": "decide_approval",
                        "arguments": {
                            "approval_id": low_id,
                            "approved": true,
                            "scope": "once"
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(low_ok.status(), StatusCode::OK);
    assert_eq!(
        rt.db.get_approval(&low_id).unwrap().unwrap().status,
        ApprovalStatus::Approved
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn realtime_cancel_mission_obeys_policy_deny_and_create_mission_auto_start_false_speaks_created() {
    use crate::bus::EventBus;
    use crate::db::missions::NewMissionParams;
    use crate::harness::copilot::CopilotSdkHarness;
    use crate::mcp_store::McpStore;
    use crate::wiki::KnowledgeBase;
    use axum::body::Body;
    use axum::http::{Method, Request};
    use http_body_util::BodyExt;
    use jarvis_core::{EventKind, JarvisConfig};
    use std::sync::RwLock as StdRwLock;
    use tower::ServiceExt;

    let dir = std::env::temp_dir().join(format!("jarvis-voice-pol-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    let mut cfg = JarvisConfig::default();
    cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
    cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
    cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();
    cfg.providers.copilot.mock_mode = true;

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

    let perms = AgentPermissions {
        denied_tools: vec!["jarvis_mission_cancel".to_string()],
        ..Default::default()
    };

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
            skills: Vec::new(),
            disabled_skills: Vec::new(),
            permissions: perms,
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
            personality: None,
            voice: None,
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

    let mut bus_rx = rt.bus.subscribe_durable();
    let app = router().with_state(Arc::clone(&rt));

    // 1. create_mission(auto_start: false) speaks "Created mission ..." (NOT "Started mission ...")
    let create_resp = app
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
                            "title": "Audit Voice Pipeline",
                            "goal": "Verify voice audit trail",
                            "auto_start": false
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let create_bytes = create_resp.into_body().collect().await.unwrap().to_bytes();
    let create_json: RealtimeVoiceToolCallResponse = serde_json::from_slice(&create_bytes).unwrap();
    let spoken = create_json.spoken_summary.as_deref().unwrap_or("");
    assert!(
        spoken.starts_with("Created mission Audit Voice Pipeline"),
        "expected 'Created mission ...' for auto_start=false, got: {spoken}"
    );
    assert!(!spoken.starts_with("Started mission"));

    // Verify durable audit BusEvent was published with correlation ID for create_mission
    let mut saw_create_audit = false;
    while let Ok(evt) = bus_rx.try_recv() {
        if evt.topic == "voice.realtime.tool.create_mission" {
            assert_eq!(evt.kind, EventKind::ToolCallCompleted);
            assert!(!evt.correlation.correlation_id.trim().is_empty());
            assert_eq!(evt.payload.get("ok").and_then(|v| v.as_bool()), Some(true));
            saw_create_audit = true;
        }
    }
    assert!(saw_create_audit, "expected durable audit BusEvent for create_mission");

    // 2. Seed a running mission and attempt cancel_mission -> denied by policy (403)
    let mission = rt
        .db
        .create_mission(NewMissionParams {
            title: "Protected Mission".to_string(),
            goal: "Stay running".to_string(),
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

    let cancel_resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/voice/realtime/tool-call")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "tool": "cancel_mission",
                        "arguments": { "mission_id": mission.id }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cancel_resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        rt.db.get_mission(&mission.id).unwrap().unwrap().status,
        MissionStatus::Running
    );

    let mut saw_deny_audit = false;
    while let Ok(evt) = bus_rx.try_recv() {
        if evt.topic == "voice.realtime.tool.cancel_mission" {
            assert_eq!(evt.kind, EventKind::PolicyDecisionRecorded);
            assert!(!evt.correlation.correlation_id.trim().is_empty());
            assert_eq!(
                evt.payload.get("policy_blocked").and_then(|v| v.as_bool()),
                Some(true)
            );
            saw_deny_audit = true;
        }
    }
    assert!(saw_deny_audit, "expected durable PolicyDecisionRecorded audit event for denied cancel_mission");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn mocked_stt_and_tts_calls_increment_global_usage_and_retry_transients() {
    use axum::body::Body;
    use axum::http::{HeaderMap, Method, Request};
    use axum::routing::post;
    use axum::Router;
    use http_body_util::BodyExt;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;
    use tower::ServiceExt;

    let (dir, rt) = make_voice_test_runtime();

    let stt_hits = Arc::new(AtomicUsize::new(0));
    let tts_hits = Arc::new(AtomicUsize::new(0));
    let stub = Router::new()
        .route(
            "/v1/audio/transcriptions",
            post({
                let hits = Arc::clone(&stt_hits);
                move || {
                    let hits = Arc::clone(&hits);
                    async move {
                        let n = hits.fetch_add(1, Ordering::SeqCst);
                        if n == 0 {
                            let mut h = HeaderMap::new();
                            h.insert(header::RETRY_AFTER, "0".parse().unwrap());
                            return (StatusCode::SERVICE_UNAVAILABLE, h, "retry me".to_string());
                        }
                        (
                            StatusCode::OK,
                            HeaderMap::new(),
                            json!({ "text": "Hello from mocked STT" }).to_string(),
                        )
                    }
                }
            }),
        )
        .route(
            "/v1/audio/speech",
            post({
                let hits = Arc::clone(&tts_hits);
                move || {
                    let hits = Arc::clone(&hits);
                    async move {
                        let n = hits.fetch_add(1, Ordering::SeqCst);
                        if n == 0 {
                            let mut h = HeaderMap::new();
                            h.insert(header::RETRY_AFTER, "0".parse().unwrap());
                            return (StatusCode::TOO_MANY_REQUESTS, h, Body::from("slow down"));
                        }
                        (StatusCode::OK, HeaderMap::new(), Body::from(vec![0xFF, 0xFB, 0x90, 0x00]))
                    }
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, stub).await;
    });

    {
        let mut vc = rt.live_voice.write().unwrap();
        vc.openai_base_url = format!("http://{addr}/v1");
        vc.stt_provider = "openai".to_string();
    }
    let openai_env = rt.voice_config().openai_api_key_env;
    rt.secrets
        .set_secret(&openai_env, "sk-voice-usage-test-1234", "voice", "test")
        .unwrap();

    let u0 = rt.db.get_global_usage("all", &HashMap::new()).unwrap();
    assert_eq!(u0.summary.calls, 0);

    let app = router().with_state(Arc::clone(&rt));

    // 1. Mocked STT call (retries once on 503 then succeeds -> increments usage)
    let audio_b64 = BASE64_STANDARD.encode(b"fake-audio-payload-for-stt-test");
    let stt_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/voice/transcribe")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "audio_base64": audio_b64,
                        "mime_type": "audio/webm",
                        "provider": "openai"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stt_resp.status(), StatusCode::OK);
    let stt_bytes = stt_resp.into_body().collect().await.unwrap().to_bytes();
    let stt_json: Value = serde_json::from_slice(&stt_bytes).unwrap();
    assert_eq!(stt_json["text"], "Hello from mocked STT");
    assert_eq!(stt_hits.load(Ordering::SeqCst), 2);

    let u1 = rt.db.get_global_usage("all", &HashMap::new()).unwrap();
    assert_eq!(u1.summary.calls, 1);

    // 2. Mocked TTS call (retries once on 429 then succeeds -> increments usage again)
    let tts_resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/voice/speak")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "text": "Deployment succeeded cleanly.",
                        "provider": "openai",
                        "voice": "nova"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(tts_resp.status(), StatusCode::OK);
    assert_eq!(tts_hits.load(Ordering::SeqCst), 2);

    let u2 = rt.db.get_global_usage("all", &HashMap::new()).unwrap();
    assert_eq!(u2.summary.calls, 2);

    server.abort();
    crate::redact::set_runtime_secrets(Vec::new());
    let _ = std::fs::remove_dir_all(&dir);
}

