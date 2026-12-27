use super::*;
use crate::bus::EventBus;
use crate::db::Database;
use crate::harness::copilot::CopilotSdkHarness;
use crate::mcp_store::McpStore;
use crate::secrets::{collect_configured_secret_names, load_non_sensitive_dotenv, SecretStore};
use crate::wiki::KnowledgeBase;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use jarvis_core::{
    AgentDefinition, AgentFrontmatter, AgentPermissions, AutonomyTier, BusEvent,
    CaptureToWikiResponse, CorrelationContext, CreateMissionResponse, DryRunReport, EventKind,
    EventRecipesResponse, MissionDeliverable, MissionDetailResponse, MissionRecord,
    RunStatus, SpecialistArchetypeTemplate, StandingRuleRecord, TestEventResponse,
    TodayBriefingResponse, TriggerSpec, JarvisConfig,
};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::RwLock as StdRwLock;
use tower::ServiceExt;
use uuid::Uuid;

struct PendingStubHarness;

#[async_trait::async_trait]
impl crate::harness::AgentHarness for PendingStubHarness {
    fn name(&self) -> &str {
        "pending-stub-harness"
    }

    fn capabilities(&self) -> jarvis_core::HarnessCapabilities {
        jarvis_core::HarnessCapabilities {
            filesystem: true,
            shell: true,
            mcp: true,
            subagents: true,
            streaming: true,
            approvals: true,
            clarifications: true,
            infinite_sessions: true,
        }
    }

    async fn list_builtin_tools(&self) -> anyhow::Result<Vec<jarvis_core::HarnessToolSummary>> {
        Ok(Vec::new())
    }

    async fn send_turn(
        &self,
        _req: crate::harness::HarnessTurnRequest,
        _event_tx: tokio::sync::mpsc::UnboundedSender<crate::harness::HarnessEvent>,
    ) -> anyhow::Result<crate::harness::HarnessTurnResult> {
        std::future::pending::<()>().await;
        unreachable!()
    }

    async fn respond_permission(
        &self,
        _: &str,
        _: bool,
        _: &str,
        _: Option<String>,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    async fn configure_session(
        &self,
        _: &str,
        _: Option<&str>,
        _: Option<&str>,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    async fn respond_user_input(
        &self,
        _: &str,
        _: String,
        _: bool,
        _: bool,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    async fn respond_tool_invocation(
        &self,
        _: &str,
        _: bool,
        _: String,
        _: Option<String>,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    async fn cancel_session(&self, _: &str, _: Option<&str>) -> anyhow::Result<()> {
        Ok(())
    }

    async fn delete_session(&self, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

fn build_test_router(
    dotenv_contents: Option<&str>,
) -> (Router, Arc<AgentRuntime>, PathBuf) {
    build_test_router_with_harness(dotenv_contents, None)
}

fn build_test_router_with_harness(
    dotenv_contents: Option<&str>,
    custom_harness: Option<Arc<dyn crate::harness::AgentHarness>>,
) -> (Router, Arc<AgentRuntime>, PathBuf) {
    let dir = std::env::temp_dir().join(format!("jarvis-api-secrets-{}", Uuid::new_v4()));
    fs::create_dir_all(dir.join("agents")).unwrap();
    let dotenv_path = dir.join(".env");
    if let Some(content) = dotenv_contents {
        fs::write(&dotenv_path, content).unwrap();
    }

    let mut cfg = JarvisConfig::default();
    cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
    cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
    cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
    cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();
    cfg.providers.copilot.mock_mode = true;

    let db = Arc::new(Database::open(std::path::Path::new(&cfg.daemon.db_path)).unwrap());
    let isolated = if dotenv_path.exists() {
        load_non_sensitive_dotenv(&dotenv_path, &collect_configured_secret_names(&cfg))
    } else {
        HashMap::new()
    };
    let key = [0x42u8; 32];
    let secrets = Arc::new(SecretStore::new_with_key(
        Arc::clone(&db),
        key,
        true,
        dotenv_path,
        isolated,
    ));
    let bus = Arc::new(EventBus::with_redaction(Arc::clone(&db), 3, true));
    let mcp_store = Arc::new(
        McpStore::load_or_migrate(PathBuf::from(&cfg.daemon.mcp_config_path), &[])
            .unwrap()
            .with_secrets(Arc::clone(&secrets)),
    );
    let kb = Arc::new(KnowledgeBase::open(PathBuf::from(&cfg.daemon.knowledge_dir)).unwrap());
    let live_copilot = Arc::new(StdRwLock::new(cfg.providers.copilot.clone()));
    let harness: Arc<dyn crate::harness::AgentHarness> = custom_harness.unwrap_or_else(|| {
        Arc::new(CopilotSdkHarness::new(
            Arc::clone(&live_copilot),
            Arc::clone(&secrets),
        ))
    });
    let rt = Arc::new(
        AgentRuntime::new_with_copilot_cfg(
            cfg,
            db,
            bus,
            harness,
            live_copilot,
            mcp_store,
            secrets,
            kb,
            Vec::new(),
        )
        .with_config_path(dir.join("jarvis.toml")),
    );
    let router = build_router(Arc::clone(&rt));
    (router, rt, dir)
}

async fn read_body_string(resp: axum::response::Response) -> String {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[tokio::test]
async fn secrets_api_write_only_crud_and_never_returns_plaintext() {
    let (app, _rt, dir) = build_test_router(None);
    let plaintext_secret = "AIzaUltraSensitiveApiKey99887766";

    // 1. PUT /api/secrets/CUSTOM_PROVIDER_KEY
    let put_req = Request::builder()
        .method(Method::PUT)
        .uri("/api/secrets/CUSTOM_PROVIDER_KEY")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "value": plaintext_secret,
                "scope": "provider",
                "description": "Custom provider key"
            })
            .to_string(),
        ))
        .unwrap();
    let put_resp = app.clone().oneshot(put_req).await.unwrap();
    assert_eq!(put_resp.status(), StatusCode::OK);
    let put_body = read_body_string(put_resp).await;
    assert!(
        !put_body.contains(plaintext_secret),
        "PUT /api/secrets response must NEVER include plaintext secret"
    );
    let put_json: serde_json::Value = serde_json::from_str(&put_body).unwrap();
    assert_eq!(put_json["name"], "CUSTOM_PROVIDER_KEY");
    assert_eq!(put_json["scope"], "provider");
    assert_eq!(put_json["source"], "vault");
    assert_eq!(put_json["configured"], true);
    assert_eq!(put_json["stored_in_vault"], true);
    assert_eq!(put_json["masked_hint"], "AIza••••7766");

    // 2. GET /api/secrets lists it and never returns plaintext
    let get_req = Request::builder()
        .method(Method::GET)
        .uri("/api/secrets")
        .body(Body::empty())
        .unwrap();
    let get_resp = app.clone().oneshot(get_req).await.unwrap();
    assert_eq!(get_resp.status(), StatusCode::OK);
    let get_body = read_body_string(get_resp).await;
    assert!(
        !get_body.contains(plaintext_secret),
        "GET /api/secrets response must NEVER include plaintext secret"
    );
    let get_json: serde_json::Value = serde_json::from_str(&get_body).unwrap();
    assert_eq!(get_json["backend_healthy"], true);
    assert_eq!(get_json["scrub_subprocess_env"], true);
    let secrets_arr = get_json["secrets"].as_array().unwrap();
    let entry = secrets_arr
        .iter()
        .find(|s| s["name"] == "CUSTOM_PROVIDER_KEY")
        .expect("stored secret present in listing");
    assert_eq!(entry["source"], "vault");
    assert_eq!(entry["masked_hint"], "AIza••••7766");

    // 3. Invalid name / empty value rejected with 400
    let bad_req = Request::builder()
        .method(Method::PUT)
        .uri("/api/secrets/CUSTOM_PROVIDER_KEY")
        .header("content-type", "application/json")
        .body(Body::from(json!({ "value": "   " }).to_string()))
        .unwrap();
    let bad_resp = app.clone().oneshot(bad_req).await.unwrap();
    assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

    // 4. DELETE /api/secrets/CUSTOM_PROVIDER_KEY
    let del_req = Request::builder()
        .method(Method::DELETE)
        .uri("/api/secrets/CUSTOM_PROVIDER_KEY")
        .body(Body::empty())
        .unwrap();
    let del_resp = app.clone().oneshot(del_req).await.unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);
    let del_json: serde_json::Value =
        serde_json::from_str(&read_body_string(del_resp).await).unwrap();
    assert_eq!(del_json["deleted"], true);
    assert_eq!(del_json["name"], "CUSTOM_PROVIDER_KEY");

    crate::redact::set_runtime_secrets(Vec::new());
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn secrets_api_import_dotenv_and_live_api_token_rotation() {
    let secret_key = format!("JARVIS_IMPORT_TEST_API_KEY_{}", Uuid::new_v4().simple());
    let dotenv = format!("# Demo\n{secret_key}=sk-imported-value-123456\n");
    let (app, rt, dir) = build_test_router(Some(&dotenv));

    // Import and scrub .env via HTTP endpoint
    let imp_req = Request::builder()
        .method(Method::POST)
        .uri("/api/secrets/import-dotenv")
        .header("content-type", "application/json")
        .body(Body::from(json!({ "scrub_dotenv": true }).to_string()))
        .unwrap();
    let imp_resp = app.clone().oneshot(imp_req).await.unwrap();
    assert_eq!(imp_resp.status(), StatusCode::OK);
    let imp_body = read_body_string(imp_resp).await;
    assert!(!imp_body.contains("sk-imported-value-123456"));
    let imp_json: serde_json::Value = serde_json::from_str(&imp_body).unwrap();
    assert_eq!(imp_json["scrubbed_dotenv"], true);
    assert!(imp_json["imported"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v.as_str() == Some(secret_key.as_str())));

    // Live API bearer token set in vault takes effect immediately on auth middleware
    rt.secrets
        .set_secret(
            &rt.cfg.security.api_token_env,
            "live-rotated-api-token-9999",
            "security",
            "API token",
        )
        .unwrap();

    let unauth_req = Request::builder()
        .method(Method::GET)
        .uri("/api/secrets")
        .body(Body::empty())
        .unwrap();
    let unauth_resp = app.clone().oneshot(unauth_req).await.unwrap();
    assert_eq!(unauth_resp.status(), StatusCode::UNAUTHORIZED);

    let auth_req = Request::builder()
        .method(Method::GET)
        .uri("/api/secrets")
        .header("authorization", "Bearer live-rotated-api-token-9999")
        .body(Body::empty())
        .unwrap();
    let auth_resp = app.clone().oneshot(auth_req).await.unwrap();
    assert_eq!(auth_resp.status(), StatusCode::OK);

    crate::redact::set_runtime_secrets(Vec::new());
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn voice_settings_patch_round_trip_and_live_secret_activation() {
    let (app, rt, dir) = build_test_router(None);
    let mut bus_rx = rt.bus.subscribe_ephemeral();

    // 1. GET /api/secrets includes purpose-named Voice slots in "voice" scope
    let secrets_req = Request::builder()
        .method(Method::GET)
        .uri("/api/secrets")
        .body(Body::empty())
        .unwrap();
    let secrets_resp = app.clone().oneshot(secrets_req).await.unwrap();
    assert_eq!(secrets_resp.status(), StatusCode::OK);
    let secrets_json: serde_json::Value =
        serde_json::from_str(&read_body_string(secrets_resp).await).unwrap();
    let secrets_arr = secrets_json["secrets"].as_array().unwrap();
    for expected_key in [
        "VOICE_AZURE_OPENAI_API_KEY",
        "VOICE_OPENAI_API_KEY",
        "VOICE_GEMINI_API_KEY",
        "VOICE_CUSTOM_API_KEY",
    ] {
        let slot = secrets_arr
            .iter()
            .find(|s| s["name"] == expected_key)
            .unwrap_or_else(|| panic!("expected voice secret slot `{expected_key}`"));
        assert_eq!(slot["scope"], "voice");
    }

    // 2. PATCH /api/settings with Azure OpenAI + Custom Voice + UX settings
    let patch_req = Request::builder()
        .method(Method::PATCH)
        .uri("/api/settings")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "voice": {
                    "stt_provider": "auto",
                    "azure_endpoint": "https://demo-res.openai.azure.com",
                    "azure_deployment": "whisper",
                    "azure_api_version": "2024-06-01",
                    "azure_api_key_env": "VOICE_AZURE_OPENAI_API_KEY",
                    "openai_base_url": "https://api.openai.com/v1",
                    "openai_stt_model": "gpt-4o-mini-transcribe",
                    "gemini_stt_model": "gemini-2.5-flash",
                    "custom_label": "Local Speaches",
                    "custom_base_url": "http://127.0.0.1:8000/v1",
                    "custom_stt_model": "Systran/faster-whisper-small",
                    "whisper_cli_path": "C:/tools/whisper-cli.exe",
                    "auto_send_after_dictation": true,
                    "auto_speak_responses": true,
                    "silence_timeout_ms": 1750
                }
            })
            .to_string(),
        ))
        .unwrap();
    let patch_resp = app.clone().oneshot(patch_req).await.unwrap();
    assert_eq!(patch_resp.status(), StatusCode::OK);
    let patch_json: serde_json::Value =
        serde_json::from_str(&read_body_string(patch_resp).await).unwrap();
    assert_eq!(patch_json["voice"]["stt_provider"], "auto");
    assert_eq!(
        patch_json["voice"]["azure_endpoint"],
        "https://demo-res.openai.azure.com"
    );
    assert_eq!(patch_json["voice"]["azure_deployment"], "whisper");
    assert_eq!(patch_json["voice"]["azure_api_version"], "2024-06-01");
    assert_eq!(
        patch_json["voice"]["azure_api_key_env"],
        "VOICE_AZURE_OPENAI_API_KEY"
    );
    assert_eq!(patch_json["voice"]["azure_api_key_configured"], false);
    assert_eq!(
        patch_json["voice"]["openai_stt_model"],
        "gpt-4o-mini-transcribe"
    );
    assert_eq!(patch_json["voice"]["custom_label"], "Local Speaches");
    assert_eq!(
        patch_json["voice"]["custom_base_url"],
        "http://127.0.0.1:8000/v1"
    );
    assert_eq!(
        patch_json["voice"]["whisper_cli_path"],
        "C:/tools/whisper-cli.exe"
    );
    assert_eq!(patch_json["voice"]["auto_send_after_dictation"], true);
    assert_eq!(patch_json["voice"]["auto_speak_responses"], true);
    assert_eq!(patch_json["voice"]["silence_timeout_ms"], 1750);

    // Verify persisted to jarvis.toml on disk
    let saved_cfg = JarvisConfig::load_raw(&dir.join("jarvis.toml")).unwrap();
    assert_eq!(
        saved_cfg.voice.azure_endpoint,
        "https://demo-res.openai.azure.com"
    );
    assert_eq!(saved_cfg.voice.azure_deployment, "whisper");
    assert_eq!(saved_cfg.voice.custom_label, "Local Speaches");
    assert_eq!(saved_cfg.voice.silence_timeout_ms, 1750);

    // Verify ephemeral control_plane.voice_updated event emitted on PATCH
    let mut saw_voice_event = false;
    while let Ok(evt) = bus_rx.try_recv() {
        if evt.topic == "control_plane.voice_updated" {
            saw_voice_event = true;
        }
    }
    assert!(
        saw_voice_event,
        "PATCH /api/settings with voice must emit control_plane.voice_updated"
    );

    // 3. Before Azure secret is set, local keyless custom_openai is available, Azure is not
    let status_before_req = Request::builder()
        .method(Method::GET)
        .uri("/api/voice/status")
        .body(Body::empty())
        .unwrap();
    let status_before_resp = app.clone().oneshot(status_before_req).await.unwrap();
    assert_eq!(status_before_resp.status(), StatusCode::OK);
    let status_before: serde_json::Value =
        serde_json::from_str(&read_body_string(status_before_resp).await).unwrap();
    assert_eq!(status_before["azure_openai_available"], false);
    assert_eq!(status_before["custom_openai_available"], true);
    assert_eq!(status_before["stt_available"], true);

    // 4. Adding VOICE_AZURE_OPENAI_API_KEY via Secrets API immediately flips Azure Voice to ready
    let azure_secret = "az-voice-secret-live-9876543210";
    let put_secret_req = Request::builder()
        .method(Method::PUT)
        .uri("/api/secrets/VOICE_AZURE_OPENAI_API_KEY")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "value": azure_secret,
                "scope": "voice",
                "description": "Azure OpenAI Voice STT key"
            })
            .to_string(),
        ))
        .unwrap();
    let put_secret_resp = app.clone().oneshot(put_secret_req).await.unwrap();
    assert_eq!(put_secret_resp.status(), StatusCode::OK);
    let put_secret_body = read_body_string(put_secret_resp).await;
    assert!(!put_secret_body.contains(azure_secret));
    let put_secret_json: serde_json::Value = serde_json::from_str(&put_secret_body).unwrap();
    assert_eq!(put_secret_json["scope"], "voice");
    assert_eq!(put_secret_json["configured"], true);

    // Secret upsert must also emit control_plane.voice_updated
    let mut saw_secret_voice_event = false;
    while let Ok(evt) = bus_rx.try_recv() {
        if evt.topic == "control_plane.voice_updated" {
            saw_secret_voice_event = true;
        }
    }
    assert!(
        saw_secret_voice_event,
        "PUT /api/secrets must emit control_plane.voice_updated"
    );

    // GET /api/voice/status now reports azure_openai as active (top priority in auto mode)
    let status_after_req = Request::builder()
        .method(Method::GET)
        .uri("/api/voice/status")
        .body(Body::empty())
        .unwrap();
    let status_after_resp = app.clone().oneshot(status_after_req).await.unwrap();
    assert_eq!(status_after_resp.status(), StatusCode::OK);
    let status_after: serde_json::Value =
        serde_json::from_str(&read_body_string(status_after_resp).await).unwrap();
    assert_eq!(status_after["azure_openai_available"], true);
    assert_eq!(status_after["active_provider"], "azure_openai");
    assert_eq!(status_after["stt_available"], true);

    // GET /api/settings reflects configured=true and NEVER leaks the plaintext secret
    let get_settings_req = Request::builder()
        .method(Method::GET)
        .uri("/api/settings")
        .body(Body::empty())
        .unwrap();
    let get_settings_resp = app.clone().oneshot(get_settings_req).await.unwrap();
    assert_eq!(get_settings_resp.status(), StatusCode::OK);
    let get_settings_body = read_body_string(get_settings_resp).await;
    assert!(
        !get_settings_body.contains(azure_secret),
        "GET /api/settings must NEVER leak plaintext secret"
    );
    let get_settings_json: serde_json::Value =
        serde_json::from_str(&get_settings_body).unwrap();
    assert_eq!(get_settings_json["voice"]["azure_api_key_configured"], true);
    assert_eq!(get_settings_json["voice"]["active_provider"], "azure_openai");
    assert_eq!(get_settings_json["voice"]["stt_available"], true);

    // 5. Clearing whisper_cli_path with null and rejecting invalid stt_provider
    let clear_req = Request::builder()
        .method(Method::PATCH)
        .uri("/api/settings")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "voice": { "whisper_cli_path": null } }).to_string(),
        ))
        .unwrap();
    let clear_resp = app.clone().oneshot(clear_req).await.unwrap();
    assert_eq!(clear_resp.status(), StatusCode::OK);
    let clear_json: serde_json::Value =
        serde_json::from_str(&read_body_string(clear_resp).await).unwrap();
    assert!(clear_json["voice"]["whisper_cli_path"].is_null());

    let bad_provider_req = Request::builder()
        .method(Method::PATCH)
        .uri("/api/settings")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "voice": { "stt_provider": "invalid_engine" } }).to_string(),
        ))
        .unwrap();
    let bad_provider_resp = app.clone().oneshot(bad_provider_req).await.unwrap();
    assert_eq!(bad_provider_resp.status(), StatusCode::BAD_REQUEST);

    crate::redact::set_runtime_secrets(Vec::new());
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn voice_keys_are_strictly_isolated_from_chat_llm_keys() {
    let (app, _rt, dir) = build_test_router(None);

    // 1. Verify Voice secret slot descriptions never advertise fallback to chat LLM keys.
    let secrets_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/secrets")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(secrets_resp.status(), StatusCode::OK);
    let secrets_json: serde_json::Value =
        serde_json::from_str(&read_body_string(secrets_resp).await).unwrap();
    let secrets_arr = secrets_json["secrets"].as_array().unwrap();
    for key in ["VOICE_GEMINI_API_KEY", "VOICE_OPENAI_API_KEY"] {
        let slot = secrets_arr
            .iter()
            .find(|s| s["name"] == key)
            .unwrap_or_else(|| panic!("expected secret slot `{key}`"));
        let desc = slot["description"].as_str().unwrap_or("");
        assert!(
            !desc.to_ascii_lowercase().contains("falls back"),
            "`{key}` slot description must not mention chat fallback: `{desc}`"
        );
    }

    // 2. Store Chat LLM keys (GEMINI_API_KEY & JARVIS_OPENAI_API_KEY) in the vault.
    for (name, val) in [
        ("GEMINI_API_KEY", "AIzaChatGeminiOnlyKey998877"),
        ("JARVIS_OPENAI_API_KEY", "sk-chat-openai-only-998877"),
    ] {
        let put_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri(format!("/api/secrets/{name}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "value": val,
                            "scope": "provider",
                            "description": "Chat LLM key"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(put_resp.status(), StatusCode::OK);
    }

    // 3. Configure Azure OpenAI Voice using a full Target URI (with empty azure_deployment).
    let patch_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri("/api/settings")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "voice": {
                            "stt_provider": "auto",
                            "azure_endpoint": "https://demo-res.openai.azure.com/openai/deployments/whisper/audio/transcriptions?api-version=2024-06-01",
                            "azure_deployment": ""
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(patch_resp.status(), StatusCode::OK);
    let patch_json: serde_json::Value =
        serde_json::from_str(&read_body_string(patch_resp).await).unwrap();

    // Chat LLM keys MUST NOT mark Gemini Voice or OpenAI Voice as configured.
    assert_eq!(patch_json["voice"]["gemini_api_key_configured"], false);
    assert_eq!(patch_json["voice"]["openai_api_key_configured"], false);
    assert_eq!(patch_json["voice"]["azure_api_key_configured"], false);

    let status_before_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/voice/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(status_before_resp.status(), StatusCode::OK);
    let status_before: serde_json::Value =
        serde_json::from_str(&read_body_string(status_before_resp).await).unwrap();
    assert_eq!(status_before["gemini_stt_available"], false);
    assert_eq!(status_before["openai_stt_available"], false);
    assert_eq!(status_before["azure_openai_available"], false);

    // 4. Setting a placeholder Azure Voice key keeps Azure unavailable.
    let placeholder_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri("/api/secrets/VOICE_AZURE_OPENAI_API_KEY")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "value": "sk-your-key-here", "scope": "voice" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(placeholder_resp.status(), StatusCode::OK);

    let status_placeholder_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/voice/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status_placeholder: serde_json::Value =
        serde_json::from_str(&read_body_string(status_placeholder_resp).await).unwrap();
    assert_eq!(status_placeholder["azure_openai_available"], false);

    // 5. Setting a real VOICE_AZURE_OPENAI_API_KEY activates Azure (via Target URI) while Gemini/OpenAI stay false.
    let real_azure_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri("/api/secrets/VOICE_AZURE_OPENAI_API_KEY")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "value": "az-real-voice-secret-998877", "scope": "voice" })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(real_azure_resp.status(), StatusCode::OK);

    let status_azure_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/voice/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status_azure: serde_json::Value =
        serde_json::from_str(&read_body_string(status_azure_resp).await).unwrap();
    assert_eq!(status_azure["azure_openai_available"], true);
    assert_eq!(status_azure["gemini_stt_available"], false);
    assert_eq!(status_azure["openai_stt_available"], false);
    assert_eq!(status_azure["active_provider"], "azure_openai");
    assert_eq!(status_azure["stt_available"], true);

    // 6. Setting dedicated VOICE_GEMINI_API_KEY and VOICE_OPENAI_API_KEY activates them.
    for (name, val) in [
        ("VOICE_GEMINI_API_KEY", "AIzaDedicatedVoiceGemini12345"),
        ("VOICE_OPENAI_API_KEY", "sk-dedicated-voice-openai-12345"),
    ] {
        let put_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri(format!("/api/secrets/{name}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "value": val, "scope": "voice" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(put_resp.status(), StatusCode::OK);
    }

    let final_settings_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/settings")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let final_settings: serde_json::Value =
        serde_json::from_str(&read_body_string(final_settings_resp).await).unwrap();
    assert_eq!(final_settings["voice"]["gemini_api_key_configured"], true);
    assert_eq!(final_settings["voice"]["openai_api_key_configured"], true);
    assert_eq!(final_settings["voice"]["azure_api_key_configured"], true);

    crate::redact::set_runtime_secrets(Vec::new());
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn today_briefing_aggregates_runs_swarms_wiki_and_latest_briefing() {
    let (app, rt, dir) = build_test_router(None);
    let briefing_text = "# Morning Briefing\n\n## Top Priorities\n- Ship the Today Command Center\n- Review the Personal Knowledge Base compile backlog\n";

    // Completed daily-briefing run with assistant output
    let t1 = rt.db.create_thread("daily-briefing", "Briefing").unwrap();
    let run1 = rt
        .db
        .create_run("daily-briefing", &t1.id, "corr-1", "schedule")
        .unwrap();
    rt.db
        .append_message(&t1.id, "assistant", briefing_text, None, None)
        .unwrap();
    rt.db
        .update_run(&run1.id, RunStatus::Completed, 1, None)
        .unwrap();

    // Completed jarvis run (excluded) + failed jarvis run (included with error preview)
    let t2 = rt.db.create_thread("jarvis", "Chat").unwrap();
    let ok_jarvis = rt.db.create_run("jarvis", &t2.id, "corr-2", "manual").unwrap();
    rt.db
        .update_run(&ok_jarvis.id, RunStatus::Completed, 1, None)
        .unwrap();
    let failed_jarvis = rt.db.create_run("jarvis", &t2.id, "corr-3", "manual").unwrap();
    rt.db
        .update_run(
            &failed_jarvis.id,
            RunStatus::Failed,
            1,
            Some("boom: provider unavailable".to_string()),
        )
        .unwrap();

    let swarm = rt
        .db
        .create_swarm("Ship Today", "Build Today view", None, None)
        .unwrap();

    rt.kb
        .write_wiki_page(
            "wiki/projects/today.md",
            "---\ntitle: Today Command Center\nsummary: Proactive daily cockpit.\n---\n\n# Today\n\nSee [[overview]].\n",
            None,
        )
        .unwrap();
    rt.kb
        .ingest_raw_source("Loose Zebra Note", None, "unreferenced zebra content")
        .unwrap();

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/today")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = read_body_string(resp).await;
    let today: TodayBriefingResponse = serde_json::from_str(&body).unwrap();

    assert!(today.pending_approvals.is_empty());
    assert!(today.pending_clarifications.is_empty());
    assert_eq!(today.recent_runs.len(), 2);
    let briefing_item = today
        .recent_runs
        .iter()
        .find(|r| r.run_id == run1.id)
        .expect("daily-briefing run listed");
    assert_eq!(briefing_item.status, "completed");
    assert!(briefing_item.summary.starts_with("# Morning Briefing ## Top Priorities"));
    assert!(briefing_item.summary.chars().count() <= 240);
    let failed_item = today
        .recent_runs
        .iter()
        .find(|r| r.run_id == failed_jarvis.id)
        .expect("failed jarvis run listed");
    assert_eq!(failed_item.agent_name, "Jarvis");
    assert_eq!(failed_item.summary, "boom: provider unavailable");
    assert!(!today.recent_runs.iter().any(|r| r.run_id == ok_jarvis.id));

    assert!(today.upcoming_automations.is_empty());
    assert_eq!(today.active_swarms.len(), 1);
    assert_eq!(today.active_swarms[0].id, swarm.id);
    assert!(today
        .recent_wiki_pages
        .iter()
        .any(|p| p.path == "wiki/projects/today.md" && p.category == "projects"));
    assert!(today.recent_wiki_pages.len() <= 6);
    assert!(today.uncompiled_raw_count >= 1);

    assert!(today.latest_briefing.available);
    assert_eq!(today.latest_briefing.run_id.as_deref(), Some(run1.id.as_str()));
    assert_eq!(today.latest_briefing.thread_id.as_deref(), Some(t1.id.as_str()));
    assert!(today.latest_briefing.generated_at.is_some());
    assert_eq!(
        today.latest_briefing.content.as_deref(),
        Some(briefing_text)
    );

    // Auto-archive: substantive briefing is archived once into raw/, short output is skipped
    let completed_run = rt.db.get_run(&run1.id).unwrap().unwrap();
    rt.maybe_archive_daily_briefing(&completed_run);
    rt.maybe_archive_daily_briefing(&completed_run);
    let date = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let archived_rel = format!("raw/{date}-daily-briefing.md");
    let archived = fs::read_to_string(dir.join("knowledge").join(&archived_rel)).unwrap();
    assert!(archived.contains("Ship the Today Command Center"));
    assert!(archived.contains(&format!("run {}", run1.id)));
    let log_md = fs::read_to_string(dir.join("knowledge").join("log.md")).unwrap();
    assert_eq!(log_md.matches("] archive | Daily Briefing").count(), 1);

    let t3 = rt.db.create_thread("daily-briefing", "Short").unwrap();
    let short_run = rt
        .db
        .create_run("daily-briefing", &t3.id, "corr-4", "schedule")
        .unwrap();
    rt.db
        .append_message(&t3.id, "assistant", "Nothing new today.", None, None)
        .unwrap();
    let short_rec = rt.db.get_run(&short_run.id).unwrap().unwrap();
    fs::remove_file(dir.join("knowledge").join(&archived_rel)).unwrap();
    rt.maybe_archive_daily_briefing(&short_rec);
    assert!(!dir.join("knowledge").join(&archived_rel).exists());

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn kb_capture_saves_raw_source_with_provenance() {
    let (app, rt, dir) = build_test_router(None);
    let mut events = rt.bus.subscribe_ephemeral();

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/kb/capture")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "title": "Deploy Checklist Idea",
                        "content": "Always run cargo check before shipping.",
                        "category": "projects",
                        "thread_id": "thread-abc"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let cap: CaptureToWikiResponse =
        serde_json::from_str(&read_body_string(resp).await).unwrap();
    assert!(cap.saved_path.starts_with("raw/"));
    assert!(cap.saved_path.ends_with("deploy-checklist-idea.md"));
    assert!(!cap.compiled);
    assert_eq!(cap.compile_run_id, None);
    assert_eq!(cap.compile_thread_id, None);

    let saved = fs::read_to_string(dir.join("knowledge").join(&cap.saved_path)).unwrap();
    assert!(saved.contains("source: \"jarvis-thread:thread-abc\""));
    assert!(saved.contains("**Suggested category:** `projects`"));
    assert!(saved.contains("Always run cargo check before shipping."));

    let evt = events.try_recv().expect("kb_updated event broadcast");
    assert_eq!(evt.topic, "control_plane.kb_updated");
    assert_eq!(evt.payload["path"], cap.saved_path);

    let bad = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/kb/capture")
                .header("content-type", "application/json")
                .body(Body::from(json!({ "title": "x", "content": "  " }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn completing_swarm_archives_digest_into_raw_once() {
    let (_app, rt, dir) = build_test_router(None);
    let swarm = rt
        .db
        .create_swarm("Wave One", "Build Today + Wiki backend", None, None)
        .unwrap();
    rt.db
        .post_swarm_message(
            &swarm.id,
            "chief-backend",
            &["coordinator".to_string()],
            "@coordinator [done] Landed /api/today and /api/kb/capture",
            "done",
        )
        .unwrap();

    crate::missions::swarm::update_swarm_status(&rt, &swarm.id, "completed")
        .await
        .unwrap()
        .unwrap();
    crate::missions::swarm::update_swarm_status(&rt, &swarm.id, "completed")
        .await
        .unwrap();

    let ov = rt.kb.overview().unwrap();
    let archived: Vec<_> = ov
        .raw_sources
        .iter()
        .filter(|r| r.path.contains("swarm-wave-one"))
        .collect();
    assert_eq!(archived.len(), 1);
    let content = fs::read_to_string(dir.join("knowledge").join(&archived[0].path)).unwrap();
    assert!(content.contains("Swarm Outcome: Wave One"));
    assert!(content.contains("Build Today + Wiki backend"));
    assert!(content.contains("Landed /api/today and /api/kb/capture"));
    assert!(content.contains(&format!("source: \"swarm:{}\"", swarm.id)));

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn tasks_rest_api_and_today_briefing_integration() {
    let (app, _rt, dir) = build_test_router(None);

    // Create tasks via POST /api/tasks (batch)
    let create_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/tasks")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "tasks": [
                            { "title": "Ship release notes", "priority": "high", "due_at": "2026-01-01T09:00:00Z", "project": "Release" },
                            { "title": "Organize bookmarks", "priority": "low" }
                        ]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_resp.status(), StatusCode::OK);
    let create_body = axum::body::to_bytes(create_resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let created_json: serde_json::Value = serde_json::from_slice(&create_body).unwrap();
    let created_arr = created_json["created"].as_array().unwrap();
    assert_eq!(created_arr.len(), 2);
    let first_id = created_arr[0]["id"].as_str().unwrap().to_string();

    // Single task via POST /api/tasks
    let single_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/tasks")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "title": "Follow up with Alex" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(single_resp.status(), StatusCode::OK);

    // GET /api/today includes pending_tasks and task_summary
    let today_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/today")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(today_resp.status(), StatusCode::OK);
    let today_body = axum::body::to_bytes(today_resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let today_json: serde_json::Value = serde_json::from_slice(&today_body).unwrap();
    assert_eq!(today_json["task_summary"]["open"], 3);
    assert_eq!(today_json["task_summary"]["overdue"], 1);
    assert_eq!(today_json["pending_tasks"].as_array().unwrap().len(), 3);

    // PATCH /api/tasks/:id marks done
    let patch_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri(format!("/api/tasks/{first_id}"))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "status": "done" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(patch_resp.status(), StatusCode::OK);
    let patch_body = axum::body::to_bytes(patch_resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let patched_json: serde_json::Value = serde_json::from_slice(&patch_body).unwrap();
    assert_eq!(patched_json["status"], "done");
    assert!(patched_json["completed_at"].is_string());

    // GET /api/tasks?no_due_date=true
    let list_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/tasks?no_due_date=true")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    let list_body = axum::body::to_bytes(list_resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let list_json: serde_json::Value = serde_json::from_slice(&list_body).unwrap();
    assert_eq!(list_json["tasks"].as_array().unwrap().len(), 2);
    assert_eq!(list_json["summary"]["completed"], 1);

    // DELETE /api/tasks/:id
    let del_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/api/tasks/{first_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);
    let del_body = axum::body::to_bytes(del_resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let del_json: serde_json::Value = serde_json::from_slice(&del_body).unwrap();
    assert_eq!(del_json["deleted"], true);

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn event_recipes_and_test_event_matched_agent_detection() {
    let (app, rt, dir) = build_test_router(None);

    // Register an enabled wildcard event agent, an enabled watch-folder agent, and a disabled event agent
    {
        let mut guard = rt.agents.write().unwrap();
        guard.insert(
            "outlook-triage".to_string(),
            AgentDefinition {
                meta: AgentFrontmatter {
                    id: "outlook-triage".to_string(),
                    name: "Outlook Triage".to_string(),
                    version: "1.0.0".to_string(),
                    description: "Triages incoming Outlook emails".to_string(),
                    enabled: true,
                    provider: None,
                    model: None,
                    working_directory: None,
                    permission_mode: None,
                    agent_mode: None,
                    fresh_thread_per_run: Some(true),
                    max_steps: 5,
                    triggers: vec![TriggerSpec::Event {
                        topic: "inbox.outlook.*".to_string(),
                    }],
                    mcp_servers: Vec::new(),
                    tools: Vec::new(),
                skills: Vec::new(),
                disabled_skills: Vec::new(),
                    permissions: AgentPermissions::default(),
                    archived: false,
                    archived_at: None,
                    archetype: None,
                    autonomy_tier: None,
                    default_budget: None,
                    memory_scope: None,
                    tags: Vec::new(),
                    draft: false,
                    last_dry_run_at: None,
                    last_dry_run_passed: None,
                    personality: None,
                    voice: None,
                },
                instructions: "Triage emails".to_string(),
                source_path: dir.join("agents/outlook-triage/AGENT.md"),
            },
        );
        guard.insert(
            "downloads-sorter".to_string(),
            AgentDefinition {
                meta: AgentFrontmatter {
                    id: "downloads-sorter".to_string(),
                    name: "Downloads Sorter".to_string(),
                    version: "1.0.0".to_string(),
                    description: "Processes new PDFs".to_string(),
                    enabled: true,
                    provider: None,
                    model: None,
                    working_directory: None,
                    permission_mode: None,
                    agent_mode: None,
                    fresh_thread_per_run: Some(true),
                    max_steps: 5,
                    triggers: vec![TriggerSpec::WatchFolder {
                        path: dir.to_string_lossy().to_string(),
                        patterns: vec!["*.pdf".to_string()],
                        debounce_secs: Some(5),
                    }],
                    mcp_servers: Vec::new(),
                    tools: Vec::new(),
                skills: Vec::new(),
                disabled_skills: Vec::new(),
                    permissions: AgentPermissions::default(),
                    archived: false,
                    archived_at: None,
                    archetype: None,
                    autonomy_tier: None,
                    default_budget: None,
                    memory_scope: None,
                    tags: Vec::new(),
                    draft: false,
                    last_dry_run_at: None,
                    last_dry_run_passed: None,
                    personality: None,
                    voice: None,
                },
                instructions: "Process PDFs".to_string(),
                source_path: dir.join("agents/downloads-sorter/AGENT.md"),
            },
        );
        guard.insert(
            "paused-listener".to_string(),
            AgentDefinition {
                meta: AgentFrontmatter {
                    id: "paused-listener".to_string(),
                    name: "Paused Listener".to_string(),
                    version: "1.0.0".to_string(),
                    description: "Disabled".to_string(),
                    enabled: false,
                    provider: None,
                    model: None,
                    working_directory: None,
                    permission_mode: None,
                    agent_mode: None,
                    fresh_thread_per_run: Some(true),
                    max_steps: 5,
                    triggers: vec![TriggerSpec::Event {
                        topic: "inbox.**".to_string(),
                    }],
                    mcp_servers: Vec::new(),
                    tools: Vec::new(),
                skills: Vec::new(),
                disabled_skills: Vec::new(),
                    permissions: AgentPermissions::default(),
                    archived: false,
                    archived_at: None,
                    archetype: None,
                    autonomy_tier: None,
                    default_budget: None,
                    memory_scope: None,
                    tags: Vec::new(),
                    draft: false,
                    last_dry_run_at: None,
                    last_dry_run_passed: None,
                    personality: None,
                    voice: None,
                },
                instructions: "Paused".to_string(),
                source_path: dir.join("agents/paused-listener/AGENT.md"),
            },
        );
    }

    // 1. GET /api/events/recipes
    let recipes_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/events/recipes")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(recipes_resp.status(), StatusCode::OK);
    let recipes: EventRecipesResponse =
        serde_json::from_str(&read_body_string(recipes_resp).await).unwrap();
    assert_eq!(recipes.inbox_secret_header, "X-Jarvis-Inbox-Secret");
    assert!(recipes.recipes.len() >= 4);
    assert_eq!(recipes.active_event_agents, vec!["outlook-triage"]);
    assert_eq!(recipes.active_watch_agents, vec!["downloads-sorter"]);

    // 2. POST /api/events/test matching wildcard agent
    let test_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/events/test")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "topic": "inbox.outlook.email_received",
                        "source": "outlook",
                        "payload": { "subject": "Hello" }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(test_resp.status(), StatusCode::OK);
    let test_out: TestEventResponse =
        serde_json::from_str(&read_body_string(test_resp).await).unwrap();
    assert!(test_out.published);
    assert!(!test_out.event_id.is_empty());
    assert_eq!(test_out.topic, "inbox.outlook.email_received");
    assert_eq!(test_out.matched_agents, vec!["outlook-triage"]);

    // 3. POST /api/events/test non-matching topic
    let miss_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/events/test")
                .header("content-type", "application/json")
                .body(Body::from(json!({ "topic": "inbox.jira.created" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(miss_resp.status(), StatusCode::OK);
    let miss_out: TestEventResponse =
        serde_json::from_str(&read_body_string(miss_resp).await).unwrap();
    assert!(miss_out.matched_agents.is_empty());

    // 4. POST /api/kb/librarian/run when no uncompiled raw sources exist
    let lib_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/kb/librarian/run")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(lib_resp.status(), StatusCode::OK);
    let lib_json: serde_json::Value =
        serde_json::from_str(&read_body_string(lib_resp).await).unwrap();
    assert_eq!(lib_json["triggered"], false);
    assert_eq!(lib_json["uncompiled_count"], 0);

    // 5. GET & PATCH /api/settings memory config
    let patch_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri("/api/settings")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "memory": {
                            "proactive_wiki_recall": false,
                            "auto_librarian_enabled": true,
                            "librarian_hour_local": 4
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(patch_resp.status(), StatusCode::OK);
    let patched: serde_json::Value =
        serde_json::from_str(&read_body_string(patch_resp).await).unwrap();
    assert_eq!(patched["memory"]["proactive_wiki_recall"], false);
    assert_eq!(patched["memory"]["auto_librarian_enabled"], true);
    assert_eq!(patched["memory"]["librarian_hour_local"], 4);

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn automation_events_endpoint_filters_wildcard_and_watch_folder_triggers() {
    let (app, rt, dir) = build_test_router(None);

    let make_agent = |id: &str, triggers: Vec<TriggerSpec>| AgentDefinition {
        meta: AgentFrontmatter {
            id: id.to_string(),
            name: id.to_string(),
            version: "1.0.0".to_string(),
            description: "Test automation".to_string(),
            enabled: true,
            provider: None,
            model: None,
            working_directory: None,
            permission_mode: None,
            agent_mode: None,
            fresh_thread_per_run: Some(true),
            max_steps: 5,
            triggers,
            mcp_servers: Vec::new(),
            tools: Vec::new(),
                skills: Vec::new(),
                disabled_skills: Vec::new(),
            permissions: AgentPermissions::default(),
            archived: false,
            archived_at: None,
            archetype: None,
            autonomy_tier: None,
            default_budget: None,
            memory_scope: None,
            tags: Vec::new(),
            draft: false,
            last_dry_run_at: None,
            last_dry_run_passed: None,
            personality: None,
            voice: None,
        },
        instructions: "Handle event".to_string(),
        source_path: dir.join(format!("{id}.md")),
    };

    {
        let mut guard = rt.agents.write().unwrap();
        guard.insert(
            "hybrid-bot".to_string(),
            make_agent(
                "hybrid-bot",
                vec![
                    TriggerSpec::Event {
                        topic: "inbox.jira.*".to_string(),
                    },
                    TriggerSpec::WatchFolder {
                        path: dir.to_string_lossy().to_string(),
                        patterns: vec!["*.pdf".to_string()],
                        debounce_secs: Some(5),
                    },
                ],
            ),
        );
    }

    // Publish matching jira events, a watch event for hybrid-bot, and unrelated noise
    for i in 0..12 {
        rt.bus
            .publish(BusEvent::new(
                format!("inbox.jira.issue_{i}"),
                EventKind::InboxEventReceived,
                None,
                None,
                None,
                CorrelationContext::root(),
                json!({ "idx": i }),
            ))
            .unwrap();
    }
    rt.bus
        .publish(BusEvent::new(
            "watch.hybrid-bot",
            EventKind::InboxEventReceived,
            None,
            None,
            None,
            CorrelationContext::root(),
            json!({ "filename": "invoice.pdf" }),
        ))
        .unwrap();
    rt.bus
        .publish(BusEvent::new(
            "inbox.outlook.email",
            EventKind::InboxEventReceived,
            None,
            None,
            None,
            CorrelationContext::root(),
            json!({ "ignored": true }),
        ))
        .unwrap();
    rt.bus
        .publish(BusEvent::new(
            "watch.other-bot",
            EventKind::InboxEventReceived,
            None,
            None,
            None,
            CorrelationContext::root(),
            json!({ "ignored": true }),
        ))
        .unwrap();

    // 1. GET /api/automations/hybrid-bot/events returns newest 10 matching events
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/automations/hybrid-bot/events")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value = serde_json::from_str(&read_body_string(resp).await).unwrap();
    let events = body["events"].as_array().expect("events array");
    assert_eq!(events.len(), 10);
    assert!(events.iter().any(|e| e["topic"] == "watch.hybrid-bot"));
    assert!(events
        .iter()
        .all(|e| {
            let t = e["topic"].as_str().unwrap_or("");
            t == "watch.hybrid-bot" || t.starts_with("inbox.jira.")
        }));

    // 2. Unknown automation returns 404
    let not_found = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/automations/does-not-exist/events")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(not_found.status(), StatusCode::NOT_FOUND);

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn missions_crud_idempotency_promote_deliverables_wiki_and_usage() {
    let (app, rt, dir) =
        build_test_router_with_harness(None, Some(Arc::new(PendingStubHarness)));
    rt.agents.write().unwrap().insert(
        "jarvis".to_string(),
        AgentDefinition {
            meta: AgentFrontmatter {
                id: "jarvis".to_string(),
                name: "Jarvis".to_string(),
                version: "1.0.0".to_string(),
                description: "Primary orchestrator".to_string(),
                enabled: true,
                provider: None,
                model: None,
                working_directory: None,
                permission_mode: None,
                agent_mode: None,
                fresh_thread_per_run: Some(false),
                max_steps: 5,
                triggers: vec![TriggerSpec::Manual],
                mcp_servers: Vec::new(),
                tools: Vec::new(),
                skills: Vec::new(),
                disabled_skills: Vec::new(),
                permissions: AgentPermissions::default(),
                archived: false,
                archived_at: None,
                archetype: None,
                autonomy_tier: Some(AutonomyTier::Execute),
                default_budget: None,
                memory_scope: None,
                tags: Vec::new(),
                draft: false,
                last_dry_run_at: None,
                last_dry_run_passed: None,
                personality: None,
                voice: None,
            },
            instructions: "# Jarvis\n".to_string(),
            source_path: dir.join("agents/jarvis/AGENT.md"),
        },
    );

    // 1. POST /api/missions with Idempotency-Key -> 201 Created
    let create_payload = json!({
        "title": "Audit Auth Pipeline",
        "goal": "Review token rotation and write a hardening report",
        "mode": "single",
        "owner_agent_id": "jarvis",
        "auto_start": true
    });
    let create_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/missions")
                .header("content-type", "application/json")
                .header("Idempotency-Key", "idem-audit-auth-01")
                .body(Body::from(create_payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created: CreateMissionResponse =
        serde_json::from_str(&read_body_string(create_resp).await).unwrap();
    assert!(!created.deduplicated);
    let mission_id = created.mission.id.clone();
    assert_eq!(created.mission.title, "Audit Auth Pipeline");
    assert_eq!(created.mission.status, jarvis_core::MissionStatus::Running);

    // 2. Replaying same Idempotency-Key with same payload -> 200 OK deduplicated=true
    let dedup_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/missions")
                .header("content-type", "application/json")
                .header("Idempotency-Key", "idem-audit-auth-01")
                .body(Body::from(create_payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dedup_resp.status(), StatusCode::OK);
    let dedup: CreateMissionResponse =
        serde_json::from_str(&read_body_string(dedup_resp).await).unwrap();
    assert!(dedup.deduplicated);
    assert_eq!(dedup.mission.id, mission_id);

    // 3. Replaying same Idempotency-Key with DIFFERENT payload -> 409 Conflict
    let conflict_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/missions")
                .header("content-type", "application/json")
                .header("Idempotency-Key", "idem-audit-auth-01")
                .body(Body::from(
                    json!({
                        "title": "Totally Different",
                        "goal": "Different goal entirely"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(conflict_resp.status(), StatusCode::CONFLICT);

    // 4. GET /api/missions with search/mode/owner filters
    let list_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/missions?mode=single&owner_agent_id=jarvis&search=hardening&limit=10")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    let listed: Vec<MissionRecord> =
        serde_json::from_str(&read_body_string(list_resp).await).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, mission_id);

    // 5. PATCH /api/missions/:id and PATCH /api/missions/:id/budget
    let patch_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri(format!("/api/missions/{mission_id}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "title": "Audit Auth Pipeline v2",
                        "priority": "high",
                        "autonomy_tier": "observe"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(patch_resp.status(), StatusCode::OK);
    let patched: MissionRecord = serde_json::from_str(&read_body_string(patch_resp).await).unwrap();
    assert_eq!(patched.title, "Audit Auth Pipeline v2");
    assert_eq!(patched.priority, "high");
    assert_eq!(patched.autonomy_tier, AutonomyTier::Observe);

    let budget_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri(format!("/api/missions/{mission_id}/budget"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "profile": "deep",
                        "max_tool_calls": 120
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(budget_resp.status(), StatusCode::OK);
    let budget_updated: MissionRecord =
        serde_json::from_str(&read_body_string(budget_resp).await).unwrap();
    assert_eq!(budget_updated.budget.profile.as_deref(), Some("deep"));
    assert_eq!(budget_updated.budget.max_tool_calls, Some(120));

    // 6. Deliverables CRUD + save-to-wiki
    let del_create_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/missions/{mission_id}/deliverables"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "kind": "markdown_report",
                        "title": "Auth Hardening Findings",
                        "summary": "Key token rotation checks",
                        "content": "# Findings\n\nAll rotation paths verified."
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_create_resp.status(), StatusCode::CREATED);
    let deliverable: MissionDeliverable =
        serde_json::from_str(&read_body_string(del_create_resp).await).unwrap();

    let del_patch_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri(format!(
                    "/api/missions/{mission_id}/deliverables/{}",
                    deliverable.id
                ))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "status": "approved" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_patch_resp.status(), StatusCode::OK);
    let del_patched: MissionDeliverable =
        serde_json::from_str(&read_body_string(del_patch_resp).await).unwrap();
    assert_eq!(del_patched.status, jarvis_core::DeliverableStatus::Approved);

    let global_del_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/deliverables?mission_id={mission_id}&kind=markdown_report&limit=5"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(global_del_resp.status(), StatusCode::OK);
    let global_dels: Vec<MissionDeliverable> =
        serde_json::from_str(&read_body_string(global_del_resp).await).unwrap();
    assert_eq!(global_dels.len(), 1);

    let wiki_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/deliverables/{}/save-to-wiki", deliverable.id))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "category": "projects", "compile": false }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(wiki_resp.status(), StatusCode::OK);
    let wiki_cap: CaptureToWikiResponse =
        serde_json::from_str(&read_body_string(wiki_resp).await).unwrap();
    assert!(wiki_cap.saved_path.starts_with("raw/"));

    // 7. GET /api/missions/:id detail & GET /api/missions/:id/events
    let detail_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/missions/{mission_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(detail_resp.status(), StatusCode::OK);
    let detail: MissionDetailResponse =
        serde_json::from_str(&read_body_string(detail_resp).await).unwrap();
    assert_eq!(detail.deliverables.len(), 1);
    assert!(!detail.events.is_empty());

    let events_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/missions/{mission_id}/events?since_seq=0&limit=20"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(events_resp.status(), StatusCode::OK);
    let mission_events: Vec<jarvis_core::MissionEventRecord> =
        serde_json::from_str(&read_body_string(events_resp).await).unwrap();
    assert!(mission_events.len() >= 2);

    // 8. GET /api/today exposes active_missions and recent_deliverables
    let today_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/today")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(today_resp.status(), StatusCode::OK);
    let today: TodayBriefingResponse =
        serde_json::from_str(&read_body_string(today_resp).await).unwrap();
    assert!(today.active_missions.iter().any(|m| m.id == mission_id));
    assert!(today
        .recent_deliverables
        .iter()
        .any(|d| d.id == deliverable.id));

    // 9. GET /api/usage (and /api/usage/summary) includes by_mission
    let thread_id = created.mission.coordinator_thread_id.clone().unwrap();
    let run = rt
        .db
        .create_run_for_mission(
            "jarvis",
            &thread_id,
            Some(&mission_id),
            None,
            &created.mission.correlation_id,
            "mission",
            false,
            0,
        )
        .unwrap();
    rt.db
        .insert_usage_record(&crate::db::UsageRecordInput {
            thread_id: thread_id.clone(),
            run_id: run.id.clone(),
            agent_id: "jarvis".to_string(),
            subagent_id: None,
            model: "gpt-4.1".to_string(),
            is_byok: false,
            interaction_type: Some("chat".to_string()),
            initiator: Some("user".to_string()),
            input_tokens: 1200,
            output_tokens: 800,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            premium_cost: Some(1.0),
            nano_aiu: None,
            ai_credits_status: None,
            duration_ms: Some(300),
            api_call_id: None,
        })
        .unwrap();

    let usage_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/usage?range=7d")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(usage_resp.status(), StatusCode::OK);
    let usage_json: serde_json::Value =
        serde_json::from_str(&read_body_string(usage_resp).await).unwrap();
    let by_mission = usage_json["by_mission"].as_array().unwrap();
    assert!(by_mission
        .iter()
        .any(|m| m["mission_id"] == mission_id && m["total_tokens"] == 2000));

    // 10. DELETE active mission without force -> 409; DELETE deliverable -> 200; complete -> 200
    let del_active_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/api/missions/{mission_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_active_resp.status(), StatusCode::CONFLICT);

    let del_deliv_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/api/deliverables/{}", deliverable.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_deliv_resp.status(), StatusCode::OK);

    // Complete mission
    let complete_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/missions/{mission_id}/complete"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "summary": "Completed cleanly", "accept_partial": true }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(complete_resp.status(), StatusCode::OK);
    let completed: MissionRecord =
        serde_json::from_str(&read_body_string(complete_resp).await).unwrap();
    assert_eq!(completed.status, jarvis_core::MissionStatus::Completed);

    // 11. Promote a thread -> POST /api/threads/:id/promote-mission, then fail using `error` alias, then delete
    let chat_thread = rt.db.create_thread("jarvis", "Investigate Latency").unwrap();
    rt.db
        .append_message(&chat_thread.id, "user", "Profile slow SQL queries", None, None)
        .unwrap();
    let promote_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/threads/{}/promote-mission", chat_thread.id))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "mode": "single", "auto_start": false }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(promote_resp.status(), StatusCode::CREATED);
    let promoted: CreateMissionResponse =
        serde_json::from_str(&read_body_string(promote_resp).await).unwrap();
    assert_eq!(
        promoted.mission.coordinator_thread_id.as_deref(),
        Some(chat_thread.id.as_str())
    );
    assert_eq!(promoted.mission.status, jarvis_core::MissionStatus::Queued);

    // Resume queued -> running
    let resume_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/missions/{}/resume", promoted.mission.id))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "instruction": "Start profiling" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resume_resp.status(), StatusCode::OK);
    let resumed: MissionRecord =
        serde_json::from_str(&read_body_string(resume_resp).await).unwrap();
    assert_eq!(resumed.status, jarvis_core::MissionStatus::Running);

    // Fail via `error` alias
    let fail_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/missions/{}/fail", promoted.mission.id))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "error": "Upstream DB offline" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(fail_resp.status(), StatusCode::OK);
    let failed: MissionRecord = serde_json::from_str(&read_body_string(fail_resp).await).unwrap();
    assert_eq!(failed.status, jarvis_core::MissionStatus::Failed);
    assert_eq!(failed.error.as_deref(), Some("Upstream DB offline"));

    // Delete terminal mission
    let del_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/api/missions/{}", promoted.mission.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_ok.status(), StatusCode::OK);

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn workforce_templates_draft_dry_run_activate_and_autonomy_patch() {
    let (app, rt, dir) = build_test_router(None);
    let mut bus_rx = rt.bus.subscribe();

    // 1. GET /api/workforce/templates returns all 5 archetypes with Decision 3 defaults
    let tpl_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/workforce/templates")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(tpl_resp.status(), StatusCode::OK);
    let templates: Vec<SpecialistArchetypeTemplate> =
        serde_json::from_str(&read_body_string(tpl_resp).await).unwrap();
    assert_eq!(templates.len(), 5);
    assert!(templates
        .iter()
        .any(|t| t.id == jarvis_core::ArchetypeId::Sentinel
            && t.default_autonomy_tier == AutonomyTier::Observe));

    // 2. POST /api/workforce/specialists/draft -> 201 Created (draft=true, enabled=false)
    let draft_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/workforce/specialists/draft")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "name": "Build Sentinel",
                        "description": "Monitors nightly CI status",
                        "archetype": "sentinel",
                        "instructions": "Inspect nightly CI results and summarize failures."
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(draft_resp.status(), StatusCode::CREATED);
    let draft_json: serde_json::Value =
        serde_json::from_str(&read_body_string(draft_resp).await).unwrap();
    assert_eq!(draft_json["status"], "drafted");
    assert_eq!(draft_json["id"], "build-sentinel");
    assert_eq!(draft_json["agent"]["draft"], true);
    assert_eq!(draft_json["agent"]["enabled"], false);
    assert_eq!(draft_json["agent"]["autonomy_tier"], "observe");

    // 3. Anti-sprawl duplicate detection returns status = "duplicate_detected"
    let dup_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/workforce/specialists/draft")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "id": "build-sentinel-20261224",
                        "name": "Build Sentinel 2026",
                        "description": "Duplicate sentinel",
                        "archetype": "sentinel",
                        "instructions": "Monitor CI."
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dup_resp.status(), StatusCode::OK);
    let dup_json: serde_json::Value =
        serde_json::from_str(&read_body_string(dup_resp).await).unwrap();
    assert_eq!(dup_json["status"], "duplicate_detected");
    assert_eq!(dup_json["existing_id"], "build-sentinel");

    // 4. POST /api/workforce/specialists/:id/dry-run -> 200 DryRunReport
    let dry_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/workforce/specialists/build-sentinel/dry-run")
                .header("content-type", "application/json")
                .body(Body::from(json!({ "prompt": "Run validation check" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dry_resp.status(), StatusCode::OK);
    let report: DryRunReport = serde_json::from_str(&read_body_string(dry_resp).await).unwrap();
    assert_eq!(report.specialist_id, "build-sentinel");
    assert!(report.passed);
    assert!(!report.run_id.is_empty());

    // 5. POST /api/workforce/specialists/:id/activate -> draft=false, enabled=true
    let act_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/workforce/specialists/build-sentinel/activate")
                .header("content-type", "application/json")
                .body(Body::from(json!({ "enable_triggers": true }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(act_resp.status(), StatusCode::OK);
    let act_body = read_body_string(act_resp).await;
    let act_json: serde_json::Value = serde_json::from_str(&act_body).unwrap();
    assert_eq!(act_json["activated"], true);
    assert_eq!(act_json["draft"], false);
    assert_eq!(act_json["enabled"], true);
    assert_eq!(act_json["agent"]["enabled"], true);

    // 6. PATCH /api/agents/:id/autonomy updates AGENT.md, reloads, emits SpecialistUpdated
    let auto_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri("/api/agents/build-sentinel/autonomy")
                .header("content-type", "application/json")
                .body(Body::from(json!({ "autonomy_tier": "recommend" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(auto_resp.status(), StatusCode::OK);
    let updated_agent: jarvis_core::AgentSummary =
        serde_json::from_str(&read_body_string(auto_resp).await).unwrap();
    assert_eq!(updated_agent.autonomy_tier, Some(AutonomyTier::Recommend));

    // Confirm persisted on disk & SpecialistUpdated emitted
    let on_disk =
        AgentDefinition::from_markdown_file(&dir.join("agents/build-sentinel/AGENT.md")).unwrap();
    assert_eq!(on_disk.meta.autonomy_tier, Some(AutonomyTier::Recommend));

    let mut saw_autonomy_event = false;
    while let Ok(evt) = bus_rx.try_recv() {
        if evt.kind == EventKind::SpecialistUpdated
            && evt.topic == "specialist.build-sentinel.autonomy_updated"
        {
            saw_autonomy_event = true;
        }
    }
    assert!(
        saw_autonomy_event,
        "PATCH /api/agents/:id/autonomy must emit EventKind::SpecialistUpdated"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn standing_rules_crud_and_live_guardrails_autonomy_settings() {
    let (app, rt, dir) = build_test_router(None);

    // 1. Standing Rules CRUD: POST -> GET -> PATCH -> DELETE
    let create_rule_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/rules")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "agent_id": "jarvis",
                        "tool_pattern": "mcp:jira:add_comment",
                        "category": "mcp_write",
                        "max_risk": "medium",
                        "ttl_hours": 24,
                        "note": "Allow Jira comments during sprint"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_rule_resp.status(), StatusCode::CREATED);
    let rule: StandingRuleRecord =
        serde_json::from_str(&read_body_string(create_rule_resp).await).unwrap();
    assert_eq!(rule.tool_pattern, "mcp:jira:add_comment");
    assert!(rule.enabled);
    assert!(rule.expires_at.is_some());

    // GET /api/rules?agent_id=jarvis
    let list_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/rules?agent_id=jarvis")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    let rules: Vec<StandingRuleRecord> =
        serde_json::from_str(&read_body_string(list_resp).await).unwrap();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].id, rule.id);

    // GET /api/metrics reflects active_standing_rules == 1
    let metrics_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let metrics_json: serde_json::Value =
        serde_json::from_str(&read_body_string(metrics_resp).await).unwrap();
    assert_eq!(metrics_json["active_standing_rules"], 1);

    // PATCH /api/rules/:id disables rule
    let patch_rule_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri(format!("/api/rules/{}", rule.id))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "enabled": false, "note": "Paused" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(patch_rule_resp.status(), StatusCode::OK);
    let patched_rule: StandingRuleRecord =
        serde_json::from_str(&read_body_string(patch_rule_resp).await).unwrap();
    assert!(!patched_rule.enabled);
    assert_eq!(patched_rule.note.as_deref(), Some("Paused"));

    // DELETE /api/rules/:id
    let del_rule_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/api/rules/{}", rule.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_rule_resp.status(), StatusCode::OK);

    // 2. PATCH /api/settings updates guardrails.max_concurrent_runs (live limiter!),
    //    guardrails.budget_presets, guardrails.default_mission_budget, and autonomy.default_tier
    assert_eq!(rt.concurrency.snapshot().max_background, 6);
    let patch_settings_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri("/api/settings")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "guardrails": {
                            "max_concurrent_runs": 10,
                            "max_concurrent_workers_per_mission": 5,
                            "idempotency_ttl_secs": 43200,
                            "default_mission_budget": {
                                "profile": "standard",
                                "max_tokens": 600000,
                                "max_tool_calls": 75,
                                "max_wall_clock_secs": 1200,
                                "max_workers": 4,
                                "warn_threshold_pct": 85
                            },
                            "budget_presets": {
                                "quick": {
                                    "profile": "quick",
                                    "max_tokens": 120000,
                                    "max_tool_calls": 18,
                                    "max_wall_clock_secs": 240,
                                    "max_workers": 1,
                                    "warn_threshold_pct": 75
                                }
                            }
                        },
                        "autonomy": {
                            "default_tier": "observe"
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(patch_settings_resp.status(), StatusCode::OK);
    let settings_json: serde_json::Value =
        serde_json::from_str(&read_body_string(patch_settings_resp).await).unwrap();

    assert_eq!(settings_json["guardrails"]["max_concurrent_runs"], 10);
    assert_eq!(
        settings_json["guardrails"]["max_concurrent_workers_per_mission"],
        5
    );
    assert_eq!(settings_json["guardrails"]["idempotency_ttl_secs"], 43200);
    assert_eq!(
        settings_json["guardrails"]["default_mission_budget"]["max_tokens"],
        600000
    );
    assert_eq!(
        settings_json["guardrails"]["budget_presets"]["quick"]["max_tokens"],
        120000
    );
    assert!(settings_json["guardrails"]["budget_presets"]["deep"].is_object());
    assert_eq!(settings_json["autonomy"]["default_tier"], "observe");

    // Live concurrency limiter updated immediately without restart!
    assert_eq!(rt.concurrency.snapshot().max_background, 10);

    // Persisted cleanly to jarvis.toml on disk!
    let saved_cfg = JarvisConfig::load_raw(&dir.join("jarvis.toml")).unwrap();
    assert_eq!(saved_cfg.guardrails.max_concurrent_runs, 10);
    assert_eq!(saved_cfg.guardrails.max_concurrent_workers_per_mission, 5);
    assert_eq!(saved_cfg.guardrails.idempotency_ttl_secs, 43200);
    assert_eq!(
        saved_cfg.guardrails.default_mission_budget.max_tokens,
        Some(600_000)
    );
    assert_eq!(
        saved_cfg.guardrails.resolve_budget_preset("quick").max_tokens,
        Some(120_000)
    );
    assert_eq!(saved_cfg.autonomy.default_tier, AutonomyTier::Observe);

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn inbox_approval_decision_rejected_when_unconfigured_and_verified_with_secret() {
    let (app, rt, dir) =
        build_test_router_with_harness(None, Some(Arc::new(PendingStubHarness)));
    rt.agents.write().unwrap().insert(
        "jarvis".to_string(),
        AgentDefinition {
            meta: AgentFrontmatter {
                id: "jarvis".to_string(),
                name: "Jarvis".to_string(),
                version: "1.0.0".to_string(),
                description: "Test orchestrator".to_string(),
                enabled: true,
                provider: None,
                model: None,
                working_directory: None,
                permission_mode: None,
                agent_mode: None,
                fresh_thread_per_run: Some(true),
                max_steps: 5,
                triggers: vec![TriggerSpec::Manual],
                tools: Vec::new(),
                mcp_servers: Vec::new(),
                skills: Vec::new(),
                disabled_skills: Vec::new(),
                permissions: AgentPermissions::default(),
                archived: false,
                archived_at: None,
                archetype: None,
                autonomy_tier: Some(AutonomyTier::Execute),
                default_budget: None,
                memory_scope: None,
                tags: Vec::new(),
                draft: false,
                last_dry_run_at: None,
                last_dry_run_passed: None,
                personality: None,
                voice: None,
            },
            instructions: "Test".to_string(),
            source_path: dir.join("agents").join("jarvis").join("AGENT.md"),
        },
    );
    let thread = rt.db.create_thread("jarvis", "Inbox auth thread").unwrap();
    let run = rt
        .db
        .create_run("jarvis", &thread.id, "corr-inbox-auth", "manual")
        .unwrap();
    let approval = rt
        .db
        .create_approval_with_id(
            "appr-inbox-1",
            &run.id,
            &thread.id,
            "jarvis",
            "shell",
            json!({ "command": "echo hi" }),
            "Run command",
        )
        .unwrap();

    // 1. Without inbox secret or API token configured, approval_decision MUST be rejected (403)
    let unconfigured_decision = Request::builder()
        .method(Method::POST)
        .uri("/api/inbox/test")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "approval_id": approval.id,
                "approval_decision": true,
                "message": "approve"
            })
            .to_string(),
        ))
        .unwrap();
    let resp = app.clone().oneshot(unconfigured_decision).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        rt.db.get_approval("appr-inbox-1").unwrap().unwrap().status,
        jarvis_core::ApprovalStatus::Pending
    );

    // 2. Non-approval inbox events still work when unconfigured
    let regular_inbox = Request::builder()
        .method(Method::POST)
        .uri("/api/inbox/test")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "event_type": "note",
                "message": "Regular webhook event"
            })
            .to_string(),
        ))
        .unwrap();
    let reg_resp = app.clone().oneshot(regular_inbox).await.unwrap();
    assert_eq!(reg_resp.status(), StatusCode::ACCEPTED);

    // 3. Configure inbox secret: wrong secret -> 401; matching secret -> 202 and resolves approval
    rt.secrets
        .set_secret(
            &rt.cfg.security.inbox_secret_env,
            "inbox-secret-xyz-987",
            "security",
            "Inbox test secret",
        )
        .unwrap();

    let bad_secret = Request::builder()
        .method(Method::POST)
        .uri("/api/inbox/test")
        .header("content-type", "application/json")
        .header("x-jarvis-inbox-secret", "wrong-secret")
        .body(Body::from(
            json!({
                "approval_id": "appr-inbox-1",
                "approval_decision": true,
                "message": "approve"
            })
            .to_string(),
        ))
        .unwrap();
    let bad_resp = app.clone().oneshot(bad_secret).await.unwrap();
    assert_eq!(bad_resp.status(), StatusCode::UNAUTHORIZED);

    let ok_secret = Request::builder()
        .method(Method::POST)
        .uri("/api/inbox/test")
        .header("content-type", "application/json")
        .header("x-jarvis-inbox-secret", "inbox-secret-xyz-987")
        .body(Body::from(
            json!({
                "approval_id": "appr-inbox-1",
                "approval_decision": true,
                "message": "approve"
            })
            .to_string(),
        ))
        .unwrap();
    let ok_resp = app.clone().oneshot(ok_secret).await.unwrap();
    assert_eq!(ok_resp.status(), StatusCode::ACCEPTED);
    assert_eq!(
        rt.db.get_approval("appr-inbox-1").unwrap().unwrap().status,
        jarvis_core::ApprovalStatus::Approved
    );

    crate::redact::set_runtime_secrets(Vec::new());
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn health_reports_db_ok_secrets_healthy_and_503_on_db_failure() {
    let (app, rt, dir) = build_test_router(None);

    // 1. Healthy DB returns 200 OK with db_ok = true and secrets_healthy = true
    let ok_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);
    let ok_json: serde_json::Value =
        serde_json::from_str(&read_body_string(ok_resp).await).unwrap();
    assert_eq!(ok_json["status"], "ok");
    assert_eq!(ok_json["db_ok"], true);
    assert_eq!(ok_json["secrets_healthy"], true);

    // 2. Drop approvals table to simulate DB failure -> 503 Service Unavailable with status=degraded, db_ok=false
    {
        let conn = rusqlite::Connection::open(&rt.cfg.daemon.db_path).unwrap();
        conn.execute("DROP TABLE approvals", []).unwrap();
    }
    let degraded_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(degraded_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let deg_json: serde_json::Value =
        serde_json::from_str(&read_body_string(degraded_resp).await).unwrap();
    assert_eq!(deg_json["status"], "degraded");
    assert_eq!(deg_json["db_ok"], false);

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn metrics_aggregates_over_100_approvals_accurately_and_returns_500_on_db_error() {
    let (app, rt, dir) = build_test_router(None);
    let thread = rt.db.create_thread("jarvis", "Metrics thread").unwrap();
    let run1 = rt
        .db
        .create_run("jarvis", &thread.id, "corr-m-1", "manual")
        .unwrap();
    rt.db
        .update_run(&run1.id, RunStatus::Completed, 4, None)
        .unwrap();
    let run2 = rt
        .db
        .create_run_with_meta("jarvis", &thread.id, "corr-m-2", "manual", true, 0)
        .unwrap();
    rt.db
        .update_run(&run2.id, RunStatus::Failed, 2, Some("boom".to_string()))
        .unwrap();

    // Seed 125 decided approvals (100 approved, 25 rejected) — exceeds old LIMIT 100 truncation!
    for i in 0..125usize {
        let appr_id = format!("appr-metric-{i}");
        rt.db
            .create_approval_with_id(
                &appr_id,
                &run1.id,
                &thread.id,
                "jarvis",
                "shell",
                json!({ "i": i }),
                "metrics test",
            )
            .unwrap();
        let approved = i < 100;
        rt.db.decide_approval(&appr_id, approved, None).unwrap();
    }

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let m: serde_json::Value = serde_json::from_str(&read_body_string(resp).await).unwrap();
    assert_eq!(m["total_runs"], 2);
    assert_eq!(m["completed"], 1);
    assert_eq!(m["failed"], 1);
    assert_eq!(m["dry_runs"], 1);
    assert_eq!(m["decided_approvals"], 125);
    assert_eq!(m["approval_rate_pct"], 80.0);
    assert!(m["notification_deliveries_ok"].is_u64());
    assert!(m["notification_deliveries_failed"].is_u64());

    // Simulate DB error -> /api/metrics and /api/traces MUST return 500 (never silent empty 200)
    {
        let conn = rusqlite::Connection::open(&rt.cfg.daemon.db_path).unwrap();
        conn.execute("DROP TABLE runs", []).unwrap();
    }
    let err_metrics = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(err_metrics.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let err_traces = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/traces")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(err_traces.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn trace_detail_endpoint_returns_trace_b_events_even_after_350_trace_a_events() {
    let (app, rt, dir) = build_test_router(None);

    let corr_b = CorrelationContext {
        correlation_id: "corr-trace-b".to_string(),
        hop_count: 0,
        causation_event_id: None,
    };
    for i in 0..3 {
        rt.bus
            .publish(BusEvent::new(
                format!("trace.b.{i}"),
                EventKind::CustomTopic,
                Some("jarvis".to_string()),
                None,
                None,
                corr_b.clone(),
                json!({ "idx": i }),
            ))
            .unwrap();
    }

    let corr_a = CorrelationContext {
        correlation_id: "corr-trace-a".to_string(),
        hop_count: 0,
        causation_event_id: None,
    };
    for i in 0..350 {
        rt.bus
            .publish(BusEvent::new(
                format!("trace.a.{i}"),
                EventKind::CustomTopic,
                Some("jarvis".to_string()),
                None,
                None,
                corr_a.clone(),
                json!({ "idx": i }),
            ))
            .unwrap();
    }

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/traces/corr-trace-b")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let trace_b: serde_json::Value = serde_json::from_str(&read_body_string(resp).await).unwrap();
    assert_eq!(trace_b["correlation_id"], "corr-trace-b");
    let events = trace_b["events"].as_array().expect("events array");
    assert_eq!(events.len(), 3);
    assert_eq!(events[0]["topic"], "trace.b.0");
    assert_eq!(events[1]["topic"], "trace.b.1");
    assert_eq!(events[2]["topic"], "trace.b.2");

    let missing = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/traces/corr-does-not-exist")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn list_events_paginates_with_after_seq_and_limit() {
    let (app, rt, dir) = build_test_router(None);

    for i in 1..=5 {
        rt.bus
            .publish(BusEvent::new(
                format!("page.ev.{i}"),
                EventKind::CustomTopic,
                None,
                None,
                None,
                CorrelationContext::root(),
                json!({ "n": i }),
            ))
            .unwrap();
    }

    // Page 1: after_seq=0&limit=2 -> first 2 events in ascending seq order
    let p1_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/events?after_seq=0&limit=2")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(p1_resp.status(), StatusCode::OK);
    let p1: Vec<BusEvent> = serde_json::from_str(&read_body_string(p1_resp).await).unwrap();
    assert_eq!(p1.len(), 2);
    assert_eq!(p1[0].topic, "page.ev.1");
    assert_eq!(p1[1].topic, "page.ev.2");
    let seq2 = p1[1].seq.expect("seq populated");
    assert!(p1[0].seq.unwrap() < seq2);

    // Page 2: after_seq=seq2&limit=2 -> events 3 & 4
    let p2_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/events?after_seq={seq2}&limit=2"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(p2_resp.status(), StatusCode::OK);
    let p2: Vec<BusEvent> = serde_json::from_str(&read_body_string(p2_resp).await).unwrap();
    assert_eq!(p2.len(), 2);
    assert_eq!(p2[0].topic, "page.ev.3");
    assert_eq!(p2[1].topic, "page.ev.4");
    let seq4 = p2[1].seq.expect("seq populated");

    // Page 3: after_seq=seq4&limit=10 -> event 5
    let p3_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/events?after_seq={seq4}&limit=10"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(p3_resp.status(), StatusCode::OK);
    let p3: Vec<BusEvent> = serde_json::from_str(&read_body_string(p3_resp).await).unwrap();
    assert_eq!(p3.len(), 1);
    assert_eq!(p3[0].topic, "page.ev.5");

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn request_id_header_is_generated_and_echoed_on_api_responses() {
    let (app, _rt, dir) = build_test_router(None);

    // 1. Without X-Request-Id header -> generates and returns a UUID v4 X-Request-Id
    let resp_gen = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_gen.status(), StatusCode::OK);
    let generated_id = resp_gen
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .expect("x-request-id header present");
    assert!(
        Uuid::parse_str(generated_id).is_ok(),
        "expected generated UUID in x-request-id, got `{generated_id}`"
    );

    // 2. With client-supplied X-Request-Id -> echoes the exact ID back
    let resp_echo = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/health")
                .header("x-request-id", "client-req-42-xyz")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_echo.status(), StatusCode::OK);
    assert_eq!(
        resp_echo
            .headers()
            .get("x-request-id")
            .and_then(|v| v.to_str().ok()),
        Some("client-req-42-xyz")
    );

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn has_run_for_agent_since_ignores_dry_runs_and_non_once_triggers() {
    let (_app, rt, dir) = build_test_router(None);
    let since = chrono::Utc::now() - chrono::Duration::seconds(60);
    let thread = rt.db.create_thread("once-bot", "Once dedup").unwrap();

    // Dry-run with trigger_source = "once" MUST NOT suppress real once trigger
    rt.db
        .create_run_with_meta("once-bot", &thread.id, "c-dry", "once", true, 0)
        .unwrap();
    assert!(!rt.db.has_run_for_agent_since("once-bot", since).unwrap());

    // Real manual run MUST NOT suppress scheduled once trigger
    rt.db
        .create_run_with_meta("once-bot", &thread.id, "c-man", "manual", false, 0)
        .unwrap();
    assert!(!rt.db.has_run_for_agent_since("once-bot", since).unwrap());

    // Real non-dry-run once trigger DOES satisfy has_run_for_agent_since
    rt.db
        .create_run_with_meta("once-bot", &thread.id, "c-once", "once", false, 0)
        .unwrap();
    assert!(rt.db.has_run_for_agent_since("once-bot", since).unwrap());

    let _ = fs::remove_dir_all(&dir);
}
