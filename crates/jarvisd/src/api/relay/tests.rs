use super::chat_bridge::TELEGRAM_JARVIS_THREAD_TITLE;
use super::commands::process_telegram_poller_message;
use super::short_id;
use super::telegram_poller::{
    load_persisted_telegram_offset, process_telegram_clarification_callback,
    process_telegram_poll_updates, process_telegram_poller_callback,
};
use crate::api::build_router;
use crate::bus::EventBus;
use crate::db::missions::MissionListFilter;
use crate::db::Database;
use crate::harness::copilot::CopilotSdkHarness;
use crate::mcp_store::McpStore;
use crate::missions::MissionService;
use crate::policy::relay::{self, RelayAction};
use crate::relay_transport;
use crate::secrets::SecretStore;
use crate::state::AgentRuntime;
use crate::wiki::KnowledgeBase;
use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use axum::response::Response;
use chrono::Utc;
use http_body_util::BodyExt;
use jarvis_core::{
    ApprovalRecord, ApprovalStatus, CreateMissionRequest, JarvisConfig, MissionMode, MissionSource,
    MissionStatus,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::Duration;
use tower::ServiceExt;
use uuid::Uuid;

fn make_relay_test_app() -> (axum::Router, Arc<AgentRuntime>, PathBuf) {
    let dir = std::env::temp_dir().join(format!("jarvis-api-relay-test-{}", Uuid::new_v4()));
    fs::create_dir_all(dir.join("agents")).unwrap();

    let mut cfg = JarvisConfig::default();
    cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
    cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
    cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
    cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();
    cfg.providers.copilot.mock_mode = true;
    cfg.notifications.relay_enabled = true;
    cfg.notifications.public_callback_base_url = "https://jarvis.example.ts.net".to_string();

    let db = Arc::new(Database::open(std::path::Path::new(&cfg.daemon.db_path)).unwrap());
    let secrets = Arc::new(SecretStore::new_with_key(
        Arc::clone(&db),
        [0x55u8; 32],
        true,
        dir.join(".env"),
        HashMap::new(),
    ));
    secrets
        .set_secret(
            "JARVIS_RELAY_SECRET",
            "test-relay-hmac-secret-987654321",
            "security",
            "Test relay signing secret",
        )
        .unwrap();
    // Also configure API Bearer token to verify public relay callback exemption vs /api/relay/test protection!
    secrets
        .set_secret(
            "JARVIS_API_TOKEN",
            "test-bearer-api-token-123456",
            "security",
            "Test API bearer token",
        )
        .unwrap();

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

fn seed_pending_approval(
    rt: &AgentRuntime,
    approval_id: &str,
) -> (
    ApprovalRecord,
    tokio::sync::oneshot::Receiver<crate::state::AppToolApprovalDecision>,
) {
    let thread = rt.db.create_thread("jarvis", "Relay test thread").unwrap();
    let run = rt
        .db
        .create_run("jarvis", &thread.id, "corr-relay-1", "manual")
        .unwrap();
    let record = rt
        .db
        .create_approval_with_id(
            approval_id,
            &run.id,
            &thread.id,
            "deploy-bot",
            "shell",
            json!({ "command": "deploy --env staging" }),
            "Deploy build <v1.2> to staging",
        )
        .unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    rt.pending_harness_approvals.write().unwrap().insert(
        approval_id.to_string(),
        crate::state::PendingHarnessApproval {
            run_id: run.id.clone(),
            thread_id: thread.id.clone(),
            agent_id: "deploy-bot".to_string(),
            wakeup: crate::state::ApprovalWakeup::InProcessTool(tx),
        },
    );
    (record, rx)
}

async fn body_string(resp: Response) -> String {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[tokio::test]
async fn scanner_safe_get_confirmation_page_and_single_use_post_confirm() {
    let (app, rt, dir) = make_relay_test_app();
    let (_record, wakeup_rx) = seed_pending_approval(&rt, "appr-web-1");

    let secret = rt.policy.resolve_relay_signing_secret(&rt.secrets, "JARVIS_RELAY_SECRET");
    let pair = relay::mint_approval_relay_pair(
        &rt.db,
        &secret,
        "https://jarvis.example.ts.net",
        "appr-web-1",
        "teams",
        3600,
    )
    .unwrap();

    // 1. Public GET /api/relay/approvals/:token works WITHOUT Bearer token and renders escaped HTML form
    let get_uri = format!("/api/relay/approvals/{}", pair.approve_token);
    let get_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(&get_uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get_resp.status(), StatusCode::OK);
    let html = body_string(get_resp).await;
    assert!(html.contains("Confirm Approve"));
    assert!(html.contains(&format!("/api/relay/approvals/{}/confirm", pair.approve_token)));
    assert!(html.contains("Deploy build &lt;v1.2&gt; to staging"));

    // Scanner safety: repeated GET does NOT consume token or decide approval!
    let get_resp2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(&get_uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get_resp2.status(), StatusCode::OK);
    assert_eq!(
        rt.db.get_approval("appr-web-1").unwrap().unwrap().status,
        ApprovalStatus::Pending
    );

    // 2. Public POST /api/relay/approvals/:token/confirm atomically consumes & approves
    let post_uri = format!("/api/relay/approvals/{}/confirm", pair.approve_token);
    let post_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(&post_uri)
                .header(header::ACCEPT, "application/json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(post_resp.status(), StatusCode::OK);
    let post_json: Value = serde_json::from_str(&body_string(post_resp).await).unwrap();
    assert_eq!(post_json["ok"], true);
    assert_eq!(post_json["action"], "approve");
    assert_eq!(post_json["approval"]["status"], "approved");

    assert_eq!(
        rt.db.get_approval("appr-web-1").unwrap().unwrap().status,
        ApprovalStatus::Approved
    );
    let wakeup = wakeup_rx.await.expect("in-process approval wakeup delivered");
    assert!(wakeup.approved);

    // 3. Replaying the same confirm POST returns 410 Gone
    let replay_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(&post_uri)
                .header(header::ACCEPT, "application/json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(replay_resp.status(), StatusCode::GONE);

    // 4. Sibling reject token was also revoked on decision -> 410 Gone
    let sibling_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/relay/approvals/{}/confirm", pair.reject_token))
                .header(header::ACCEPT, "application/json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sibling_resp.status(), StatusCode::GONE);

    // 5. Tampered token rejected with 401 Unauthorized
    let tampered_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/relay/approvals/eyJhIjoiMSJ9.invalid_sig")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(tampered_resp.status(), StatusCode::UNAUTHORIZED);

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn telegram_webhook_validates_secret_and_decides_approval() {
    let (app, rt, dir) = make_relay_test_app();
    rt.live_notifications.write().unwrap().telegram_chat_id = "123456".to_string();
    let (_record, wakeup_rx) = seed_pending_approval(&rt, "appr-tg-web-1");

    let secret = rt.policy.resolve_relay_signing_secret(&rt.secrets, "JARVIS_RELAY_SECRET");
    let cbs = relay::mint_telegram_approval_callbacks(&rt.db, &secret, "appr-tg-web-1", 3600)
        .unwrap();

    let payload = json!({
        "update_id": 1001,
        "callback_query": {
            "id": "cbq-1",
            "from": { "id": 123456 },
            "message": { "chat": { "id": 123456 } },
            "data": cbs.reject_callback_data
        }
    });

    // 1. Missing/wrong Telegram secret header -> 401 Unauthorized
    let bad_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/relay/telegram/webhook")
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-telegram-bot-api-secret-token", "wrong-secret")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_resp.status(), StatusCode::UNAUTHORIZED);

    // 2. Valid secret header -> decides approval as rejected
    let ok_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/relay/telegram/webhook")
                .header(header::CONTENT_TYPE, "application/json")
                .header(
                    "x-telegram-bot-api-secret-token",
                    "test-relay-hmac-secret-987654321",
                )
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);
    let ok_json: Value = serde_json::from_str(&body_string(ok_resp).await).unwrap();
    assert_eq!(ok_json["ok"], true);
    assert_eq!(ok_json["action"], "reject");
    assert_eq!(ok_json["status"], "rejected");
    assert_eq!(
        rt.db.get_approval("appr-tg-web-1").unwrap().unwrap().status,
        ApprovalStatus::Rejected
    );
    let wakeup = wakeup_rx
        .await
        .expect("telegram approval wakeup delivered");
    assert!(!wakeup.approved);

    // 3. Replaying Telegram callback -> 410 Gone
    let replay = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/relay/telegram/webhook")
                .header(header::CONTENT_TYPE, "application/json")
                .header(
                    "x-telegram-bot-api-secret-token",
                    "test-relay-hmac-secret-987654321",
                )
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::GONE);

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn relay_test_endpoint_requires_bearer_auth_and_reports_channel_status() {
    let (app, _rt, dir) = make_relay_test_app();

    // Without Bearer token -> 401 Unauthorized (NOT exempted!)
    let unauth = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/relay/test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // With valid Bearer token -> 200 OK with per-channel status
    let authed = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/relay/test")
                .header(header::AUTHORIZATION, "Bearer test-bearer-api-token-123456")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(authed.status(), StatusCode::OK);
    let body: Value = serde_json::from_str(&body_string(authed).await).unwrap();
    assert_eq!(body["relay_enabled"], true);
    let channels = body["channels"].as_array().expect("channels array");
    assert_eq!(channels.len(), 3);
    assert_eq!(channels[0]["channel"], "teams");
    assert_eq!(channels[1]["channel"], "slack");
    assert_eq!(channels[2]["channel"], "telegram");

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn telegram_poller_authorizes_chat_and_resolves_approval() {
    let (_app, rt, dir) = make_relay_test_app();
    let (approval, rx) = seed_pending_approval(&rt, "appr-tg-poll-1");
    let secret = rt.policy.resolve_relay_signing_secret(&rt.secrets, "JARVIS_RELAY_SECRET");
    let minted =
        relay::mint_telegram_approval_callbacks(&rt.db, &secret, &approval.id, 3600).unwrap();

    let client = reqwest::Client::new();
    // 1. Unauthorized chat is rejected WITHOUT consuming the single-use token
    let unauth_cb = relay_transport::TelegramPollCallbackQuery {
        id: "cb-unauth".to_string(),
        from: Some(relay_transport::TelegramPollUser { id: 999_999 }),
        message: Some(relay_transport::TelegramPollMessage {
            message_id: 1,
            chat: relay_transport::TelegramPollChat { id: 999_999 },
            text: Some("Approval needed".to_string()),
        }),
        data: Some(minted.approve_callback_data.clone()),
    };
    let err = process_telegram_poller_callback(&rt, &client, "", "123456", &unauth_cb)
        .await
        .unwrap_err();
    assert!(err.contains("unauthorized"));
    assert_eq!(
        rt.db.get_approval(&approval.id).unwrap().unwrap().status,
        ApprovalStatus::Pending
    );

    // 2. Authorized chat resolves approval, wakes the paused harness turn, and revokes sibling token
    let auth_cb = relay_transport::TelegramPollCallbackQuery {
        id: "cb-auth".to_string(),
        from: Some(relay_transport::TelegramPollUser { id: 123_456 }),
        message: Some(relay_transport::TelegramPollMessage {
            message_id: 2,
            chat: relay_transport::TelegramPollChat { id: 123_456 },
            text: Some("Approval needed".to_string()),
        }),
        data: Some(minted.approve_callback_data.clone()),
    };
    let (resolved_id, action) =
        process_telegram_poller_callback(&rt, &client, "", "123456", &auth_cb)
            .await
            .expect("authorized callback succeeds");
    assert_eq!(resolved_id, approval.id);
    assert_eq!(action, RelayAction::Approve);
    assert_eq!(
        rt.db.get_approval(&approval.id).unwrap().unwrap().status,
        ApprovalStatus::Approved
    );
    let decision = rx.await.expect("harness wakeup delivered");
    assert!(decision.approved);

    // 3. Replay on the same token is rejected
    let replay = process_telegram_poller_callback(&rt, &client, "", "123456", &auth_cb).await;
    assert!(replay.is_err());

    let _ = fs::remove_dir_all(&dir);
}

struct MockTelegramHarness {
    reply: String,
    delay: Duration,
}

#[async_trait::async_trait]
impl crate::harness::AgentHarness for MockTelegramHarness {
    fn name(&self) -> &str {
        "mock-telegram-harness"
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
        req: crate::harness::HarnessTurnRequest,
        _event_tx: tokio::sync::mpsc::UnboundedSender<crate::harness::HarnessEvent>,
    ) -> anyhow::Result<crate::harness::HarnessTurnResult> {
        tokio::time::sleep(self.delay).await;
        Ok(crate::harness::HarnessTurnResult {
            session_id: req.session_id,
            content: self.reply.clone(),
            reasoning_text: None,
            already_committed: false,
            tool_executions: Vec::new(),
        })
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

fn make_telegram_twoway_test_rt(
    reply: &str,
    delay: Duration,
) -> (Arc<AgentRuntime>, PathBuf) {
    let dir = std::env::temp_dir().join(format!("jarvis-tg-twoway-test-{}", Uuid::new_v4()));
    let jarvis_dir = dir.join("agents").join("jarvis");
    fs::create_dir_all(&jarvis_dir).unwrap();
    fs::write(
        jarvis_dir.join("AGENT.md"),
        "---\nid: jarvis\nname: Jarvis\nversion: 1.0.0\ndescription: Primary orchestrator\nenabled: true\nautonomy_tier: execute\ntriggers:\n  - type: manual\n---\n\n# Jarvis\n",
    )
    .unwrap();

    let mut cfg = JarvisConfig::default();
    cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
    cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
    cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
    cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();
    cfg.notifications.enabled = true;
    cfg.notifications.relay_enabled = true;
    cfg.notifications.telegram_chat_id = "123456".to_string();

    let db = Arc::new(Database::open(std::path::Path::new(&cfg.daemon.db_path)).unwrap());
    let secrets = Arc::new(SecretStore::new_with_key(
        Arc::clone(&db),
        [0x44u8; 32],
        true,
        dir.join(".env"),
        HashMap::new(),
    ));
    secrets
        .set_secret(
            "JARVIS_RELAY_SECRET",
            "test-tg-twoway-signing-secret-12345",
            "security",
            "Test relay signing secret",
        )
        .unwrap();
    let bus = Arc::new(EventBus::with_redaction(Arc::clone(&db), 3, true));
    let mcp_store = Arc::new(
        McpStore::load_or_migrate(PathBuf::from(&cfg.daemon.mcp_config_path), &[])
            .unwrap()
            .with_secrets(Arc::clone(&secrets)),
    );
    let kb = Arc::new(KnowledgeBase::open(PathBuf::from(&cfg.daemon.knowledge_dir)).unwrap());
    let live_copilot = Arc::new(StdRwLock::new(cfg.providers.copilot.clone()));
    let harness: Arc<dyn crate::harness::AgentHarness> = Arc::new(MockTelegramHarness {
        reply: reply.to_string(),
        delay,
    });
    let agents = jarvis_core::agent::load_agents_from_dir(&dir.join("agents")).unwrap();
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
            agents,
        )
        .with_config_path(dir.join("jarvis.toml")),
    );
    (rt, dir)
}

fn make_tg_msg(chat_id: i64, message_id: i64, text: &str) -> relay_transport::TelegramPollIncomingMessage {
    relay_transport::TelegramPollIncomingMessage {
        message_id,
        chat: relay_transport::TelegramPollChat { id: chat_id },
        from: Some(relay_transport::TelegramPollUser { id: chat_id }),
        text: Some(text.to_string()),
    }
}

#[tokio::test]
async fn telegram_twoway_rejects_unauthorized_chat_and_handles_help_brief_missions_approvals() {
    let (rt, dir) = make_telegram_twoway_test_rt("Mock reply", Duration::from_secs(5));
    let client = reqwest::Client::new();

    // 1. Unauthorized chat is strictly rejected without creating missions or threads
    let unauth = make_tg_msg(999_999, 10, "/mission Should never launch");
    let err = process_telegram_poller_message(&rt, &client, "", "123456", &unauth)
        .await
        .unwrap_err();
    assert!(err.contains("unauthorized"));
    assert!(rt
        .db
        .list_missions(&MissionListFilter {
            include_terminal: true,
            ..Default::default()
        })
        .unwrap()
        .is_empty());

    // 2. /help returns command cheat-sheet
    let help = process_telegram_poller_message(
        &rt,
        &client,
        "",
        "123456",
        &make_tg_msg(123_456, 11, "/help"),
    )
    .await
    .expect("/help succeeds");
    assert_eq!(help.command, "help");
    assert!(help.reply_text.contains("/brief"));
    assert!(help.reply_text.contains("/mission"));
    assert!(help.reply_text.contains("/approvals"));

    // 3. Seed one pending approval + one paused_budget mission + one running mission
    let (approval, _rx) = seed_pending_approval(&rt, "appr-tg-list-1");
    let svc = MissionService::new(Arc::clone(&rt));
    let paused_resp = svc
        .create_mission(
            CreateMissionRequest {
                title: Some("Budget Paused Audit".to_string()),
                goal: "Audit budget guard".to_string(),
                mode: MissionMode::Single,
                source: Some(MissionSource::Api),
                source_ref: Some("telegram".to_string()),
                idempotency_key: None,
                owner_agent_id: Some("jarvis".to_string()),
                coordinator_thread_id: None,
                working_directory: None,
                model: None,
                autonomy_tier: None,
                priority: None,
                budget: None,
                workers: Vec::new(),
                task_ids: Vec::new(),
                auto_start: false,
                metadata: json!({}),
            },
            None,
        )
        .await
        .unwrap();
    let breach = jarvis_core::BudgetBreachInfo {
        dimension: jarvis_core::BudgetDimension::Tokens,
        limit: 500_000.0,
        observed: 510_000.0,
        run_id: None,
        triggered_at: Utc::now(),
    };
    rt.db
        .transition_mission_status(
            &paused_resp.mission.id,
            MissionStatus::PausedBudget,
            Some(Some("Token limit reached")),
            Some(Some(&breach)),
            None,
            None,
        )
        .unwrap();

    // 4. /brief summarizes active missions, pending approvals, and paused_budget missions
    let brief = process_telegram_poller_message(
        &rt,
        &client,
        "",
        "123456",
        &make_tg_msg(123_456, 12, "/brief"),
    )
    .await
    .expect("/brief succeeds");
    assert_eq!(brief.command, "brief");
    assert_eq!(brief.approvals_listed, 1);
    assert!(brief.reply_text.contains("Pending approvals:</b> 1"));
    assert!(brief.reply_text.contains("Paused (budget):</b> 1"));
    assert!(brief.reply_text.contains("Budget Paused Audit"));

    // 5. /missions lists short 8-char ID, status, mode, and budget usage
    let missions_out = process_telegram_poller_message(
        &rt,
        &client,
        "",
        "123456",
        &make_tg_msg(123_456, 13, "/missions"),
    )
    .await
    .expect("/missions succeeds");
    assert_eq!(missions_out.command, "missions");
    assert!(missions_out
        .reply_text
        .contains(short_id(&paused_resp.mission.id)));
    assert!(missions_out.reply_text.contains("paused_budget"));
    assert!(missions_out.reply_text.contains("tok"));

    // 6. /approvals lists pending approval and mints Telegram callback tokens
    let approvals_out = process_telegram_poller_message(
        &rt,
        &client,
        "",
        "123456",
        &make_tg_msg(123_456, 14, "/approvals"),
    )
    .await
    .expect("/approvals succeeds");
    assert_eq!(approvals_out.command, "approvals");
    assert_eq!(approvals_out.approvals_listed, 1);
    assert!(approvals_out.reply_text.contains(short_id(&approval.id)));
    assert!(approvals_out.reply_text.contains("shell"));

    // 7. /resume on paused_budget clearly tells user to raise budget in Jarvis
    let resume_paused = process_telegram_poller_message(
        &rt,
        &client,
        "",
        "123456",
        &make_tg_msg(
            123_456,
            15,
            &format!("/resume {}", short_id(&paused_resp.mission.id)),
        ),
    )
    .await
    .expect("/resume on paused_budget returns guidance");
    assert_eq!(resume_paused.command, "resume");
    assert!(resume_paused.reply_text.contains("raise the mission's budget"));
    assert_eq!(
        rt.db
            .get_mission(&paused_resp.mission.id)
            .unwrap()
            .unwrap()
            .status,
        MissionStatus::PausedBudget
    );

    // 8. /resume on a queued mission transitions it cleanly to Running
    let queued_resp = svc
        .create_mission(
            CreateMissionRequest {
                title: Some("Queued Mission Resume Test".to_string()),
                goal: "Resume queued mission from Telegram".to_string(),
                mode: MissionMode::Single,
                source: Some(MissionSource::Api),
                source_ref: Some("telegram".to_string()),
                idempotency_key: None,
                owner_agent_id: Some("jarvis".to_string()),
                coordinator_thread_id: None,
                working_directory: None,
                model: None,
                autonomy_tier: None,
                priority: None,
                budget: None,
                workers: Vec::new(),
                task_ids: Vec::new(),
                auto_start: false,
                metadata: json!({}),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(queued_resp.mission.status, MissionStatus::Queued);
    let resumed = process_telegram_poller_message(
        &rt,
        &client,
        "",
        "123456",
        &make_tg_msg(
            123_456,
            16,
            &format!("/resume {}", short_id(&queued_resp.mission.id)),
        ),
    )
    .await
    .expect("/resume on queued mission succeeds");
    assert_eq!(resumed.command, "resume");
    assert!(resumed.reply_text.contains("Mission Resumed"));
    assert_eq!(
        rt.db
            .get_mission(&queued_resp.mission.id)
            .unwrap()
            .unwrap()
            .status,
        MissionStatus::Running
    );

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn telegram_twoway_mission_create_idempotency_dedup_and_cancel_by_prefix() {
    let (rt, dir) = make_telegram_twoway_test_rt("Working on it", Duration::from_secs(10));
    let client = reqwest::Client::new();

    // 1. /mission <goal> creates a durable Mission with deterministic tg-msg idempotency key
    let create_msg = make_tg_msg(123_456, 42, "/mission Audit production logs");
    let created = process_telegram_poller_message(&rt, &client, "", "123456", &create_msg)
        .await
        .expect("/mission succeeds");
    assert_eq!(created.command, "mission");
    assert!(!created.deduplicated);
    let mission_id = created.mission_id.expect("mission_id returned");
    let rec = rt.db.get_mission(&mission_id).unwrap().unwrap();
    assert_eq!(rec.mode, MissionMode::Single);
    assert_eq!(rec.source, MissionSource::Api);
    assert_eq!(rec.source_ref.as_deref(), Some("telegram"));
    assert_eq!(rec.idempotency_key.as_deref(), Some("tg-msg:123456:42"));
    assert_eq!(rec.status, MissionStatus::Running);
    assert!(created.reply_text.contains(short_id(&mission_id)));

    // 2. Repeated delivery of the same message_id deduplicates cleanly (no duplicate mission!)
    let dup = process_telegram_poller_message(&rt, &client, "", "123456", &create_msg)
        .await
        .expect("duplicate /mission deduplicates");
    assert!(dup.deduplicated);
    assert_eq!(dup.mission_id.as_deref(), Some(mission_id.as_str()));
    let all_missions = rt
        .db
        .list_missions(&MissionListFilter {
            include_terminal: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(all_missions.len(), 1);

    // 3. /cancel <8-char prefix> cancels the running mission cleanly
    let cancel_cmd = format!("/cancel {}", short_id(&mission_id));
    let canceled = process_telegram_poller_message(
        &rt,
        &client,
        "",
        "123456",
        &make_tg_msg(123_456, 43, &cancel_cmd),
    )
    .await
    .expect("/cancel succeeds");
    assert_eq!(canceled.command, "cancel");
    assert_eq!(canceled.mission_id.as_deref(), Some(mission_id.as_str()));
    assert!(canceled.reply_text.contains("Mission Canceled"));
    assert_eq!(
        rt.db.get_mission(&mission_id).unwrap().unwrap().status,
        MissionStatus::Canceled
    );

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn telegram_twoway_chat_reuses_persistent_thread_and_returns_jarvis_reply() {
    let (rt, dir) = make_telegram_twoway_test_rt(
        "All systems green <ok> & ready!",
        Duration::from_millis(10),
    );
    let client = reqwest::Client::new();

    // Turn 1: creates "Telegram · Jarvis" thread and returns HTML-escaped assistant reply
    let turn1 = process_telegram_poller_message(
        &rt,
        &client,
        "",
        "123456",
        &make_tg_msg(123_456, 100, "How is the server doing?"),
    )
    .await
    .expect("chat turn 1 succeeds");
    assert_eq!(turn1.command, "chat");
    assert!(turn1
        .reply_text
        .contains("All systems green &lt;ok&gt; &amp; ready!"));
    let thread_id_1 = turn1.thread_id.expect("thread_id present");
    let thread = rt.db.get_thread(&thread_id_1).unwrap().unwrap();
    assert_eq!(thread.title, TELEGRAM_JARVIS_THREAD_TITLE);

    // Turn 2: reuses the exact same persistent "Telegram · Jarvis" thread
    let turn2 = process_telegram_poller_message(
        &rt,
        &client,
        "",
        "123456",
        &make_tg_msg(123_456, 101, "Follow up question"),
    )
    .await
    .expect("chat turn 2 succeeds");
    assert_eq!(turn2.command, "chat");
    assert_eq!(turn2.thread_id.as_deref(), Some(thread_id_1.as_str()));

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn telegram_poller_authorizes_chat_and_resolves_clarification_choice() {
    let (rt, dir) = make_telegram_twoway_test_rt("Proceeding with Staging.", Duration::from_millis(10));
    let thread = rt.db.create_thread("jarvis", "Choice relay thread").unwrap();
    let run = rt
        .db
        .create_run("jarvis", &thread.id, "corr-cl-1", "manual")
        .unwrap();
    let cl_id = "550e8400-e29b-41d4-a716-446655440099".to_string();
    rt.db
        .create_clarification(jarvis_core::ClarificationRecord {
            id: cl_id.clone(),
            run_id: run.id,
            thread_id: thread.id,
            mission_id: None,
            parent_thread_id: None,
            parent_run_id: None,
            correlation_id: "corr-cl-1".to_string(),
            agent_id: "jarvis".to_string(),
            agent_name: "Jarvis".to_string(),
            question: "Which target?".to_string(),
            context: Some("Staging is safer.".to_string()),
            options: vec!["Staging".to_string(), "Production".to_string()],
            remember_key: None,
            status: "pending".to_string(),
            answer: None,
            remembered: false,
            created_at: Utc::now(),
            answered_at: None,
        })
        .unwrap();

    let cb_data = relay_transport::build_telegram_clarification_callback(&cl_id, 1);
    assert!(cb_data.len() <= 64);

    let client = reqwest::Client::new();
    // 1. Unauthorized chat is rejected without answering the clarification
    let unauth_cb = relay_transport::TelegramPollCallbackQuery {
        id: "cb-cl-unauth".to_string(),
        from: Some(relay_transport::TelegramPollUser { id: 999_999 }),
        message: Some(relay_transport::TelegramPollMessage {
            message_id: 1,
            chat: relay_transport::TelegramPollChat { id: 999_999 },
            text: Some("Choice needed".to_string()),
        }),
        data: Some(cb_data.clone()),
    };
    let err = process_telegram_clarification_callback(&rt, &client, "", "123456", &unauth_cb)
        .await
        .unwrap_err();
    assert!(err.contains("unauthorized"));
    assert_eq!(
        rt.db.get_clarification(&cl_id).unwrap().unwrap().status,
        "pending"
    );

    // 2. Authorized chat resolves the clarification with the selected option
    let auth_cb = relay_transport::TelegramPollCallbackQuery {
        id: "cb-cl-auth".to_string(),
        from: Some(relay_transport::TelegramPollUser { id: 123_456 }),
        message: Some(relay_transport::TelegramPollMessage {
            message_id: 2,
            chat: relay_transport::TelegramPollChat { id: 123_456 },
            text: Some("Choice needed".to_string()),
        }),
        data: Some(cb_data),
    };
    let (resolved_id, answer) =
        process_telegram_clarification_callback(&rt, &client, "", "123456", &auth_cb)
            .await
            .expect("authorized choice callback succeeds");
    assert_eq!(resolved_id, cl_id);
    assert_eq!(answer, "Production");
    let saved = rt.db.get_clarification(&cl_id).unwrap().unwrap();
    assert_eq!(saved.status, "answered");
    assert_eq!(saved.answer.as_deref(), Some("Production"));

    // 3. Re-tapping after already answered is cleanly rejected
    let replay =
        process_telegram_clarification_callback(&rt, &client, "", "123456", &auth_cb).await;
    assert!(replay.is_err());

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn telegram_webhook_rejects_unauthorized_chat_with_403() {
    let (app, rt, dir) = make_relay_test_app();
    rt.live_notifications.write().unwrap().telegram_chat_id = "123456".to_string();
    let (_record, _wakeup_rx) = seed_pending_approval(&rt, "appr-tg-unauth-1");

    let secret = rt
        .policy
        .resolve_relay_signing_secret(&rt.secrets, "JARVIS_RELAY_SECRET");
    let cbs = relay::mint_telegram_approval_callbacks(&rt.db, &secret, "appr-tg-unauth-1", 3600)
        .unwrap();

    // 1. Wrong chat/user ID -> 403 Forbidden (approval stays pending, token unconsumed)
    let unauth_payload = json!({
        "update_id": 2001,
        "callback_query": {
            "id": "cbq-unauth-1",
            "from": { "id": 999999 },
            "message": { "chat": { "id": 999999 } },
            "data": cbs.approve_callback_data
        }
    });
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/relay/telegram/webhook")
                .header(header::CONTENT_TYPE, "application/json")
                .header(
                    "x-telegram-bot-api-secret-token",
                    "test-relay-hmac-secret-987654321",
                )
                .body(Body::from(unauth_payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        rt.db
            .get_approval("appr-tg-unauth-1")
            .unwrap()
            .unwrap()
            .status,
        ApprovalStatus::Pending
    );

    // 2. Missing from/message metadata -> 403 Forbidden (fail-closed)
    let missing_meta_payload = json!({
        "update_id": 2002,
        "callback_query": {
            "id": "cbq-unauth-2",
            "data": cbs.approve_callback_data
        }
    });
    let resp2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/relay/telegram/webhook")
                .header(header::CONTENT_TYPE, "application/json")
                .header(
                    "x-telegram-bot-api-secret-token",
                    "test-relay-hmac-secret-987654321",
                )
                .body(Body::from(missing_meta_payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp2.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        rt.db
            .get_approval("appr-tg-unauth-1")
            .unwrap()
            .unwrap()
            .status,
        ApprovalStatus::Pending
    );

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn relay_endpoints_return_403_when_relay_disabled() {
    let (app, rt, dir) = make_relay_test_app();
    {
        let mut cfg = rt.live_notifications.write().unwrap();
        cfg.telegram_chat_id = "123456".to_string();
    }
    let (_record, _wakeup_rx) = seed_pending_approval(&rt, "appr-disabled-1");

    let secret = rt
        .policy
        .resolve_relay_signing_secret(&rt.secrets, "JARVIS_RELAY_SECRET");
    let pair = relay::mint_approval_relay_pair(
        &rt.db,
        &secret,
        "https://jarvis.example.ts.net",
        "appr-disabled-1",
        "teams",
        3600,
    )
    .unwrap();
    let cbs = relay::mint_telegram_approval_callbacks(&rt.db, &secret, "appr-disabled-1", 3600)
        .unwrap();

    // Disable remote relay
    rt.live_notifications.write().unwrap().relay_enabled = false;

    // 1. GET /api/relay/approvals/:token -> 403 Forbidden
    let get_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/relay/approvals/{}", pair.approve_token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get_resp.status(), StatusCode::FORBIDDEN);

    // 2. POST /api/relay/approvals/:token/confirm -> 403 Forbidden (approval stays pending)
    let confirm_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/relay/approvals/{}/confirm", pair.approve_token))
                .header(header::ACCEPT, "application/json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(confirm_resp.status(), StatusCode::FORBIDDEN);

    // 3. POST /api/relay/telegram/webhook -> 403 Forbidden
    let tg_payload = json!({
        "update_id": 3001,
        "callback_query": {
            "id": "cbq-disabled-1",
            "from": { "id": 123456 },
            "message": { "chat": { "id": 123456 } },
            "data": cbs.approve_callback_data
        }
    });
    let tg_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/relay/telegram/webhook")
                .header(header::CONTENT_TYPE, "application/json")
                .header(
                    "x-telegram-bot-api-secret-token",
                    "test-relay-hmac-secret-987654321",
                )
                .body(Body::from(tg_payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(tg_resp.status(), StatusCode::FORBIDDEN);

    assert_eq!(
        rt.db
            .get_approval("appr-disabled-1")
            .unwrap()
            .unwrap()
            .status,
        ApprovalStatus::Pending
    );

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn telegram_poller_persists_offset_across_restart_and_deduplicates_updates() {
    let (rt, dir) = make_telegram_twoway_test_rt("Ack", Duration::from_millis(10));
    let client = reqwest::Client::new();
    let bot_token = "123456:TEST_BOT_TOKEN_FOR_OFFSET_PERSISTENCE";
    let token_fp = relay::token_sha256_hex(bot_token);

    assert_eq!(load_persisted_telegram_offset(&rt.db, &token_fp), None);

    // 1. Initial poll batch with update_id 100 and 101
    let mut offset = load_persisted_telegram_offset(&rt.db, &token_fp);
    let batch1 = vec![
        relay_transport::TelegramPollUpdate {
            update_id: 100,
            callback_query: None,
            message: Some(make_tg_msg(123_456, 1, "/help")),
        },
        relay_transport::TelegramPollUpdate {
            update_id: 101,
            callback_query: None,
            message: Some(make_tg_msg(123_456, 2, "/brief")),
        },
    ];
    let processed1 =
        process_telegram_poll_updates(&rt, &client, "", &token_fp, &mut offset, batch1).await;
    assert_eq!(processed1, 2);
    assert_eq!(offset, Some(102));
    assert_eq!(load_persisted_telegram_offset(&rt.db, &token_fp), Some(102));

    // 2. Simulate restart: reload offset from SQLite and replay overlapping updates [100, 101, 102]
    let mut restarted_offset = load_persisted_telegram_offset(&rt.db, &token_fp);
    assert_eq!(restarted_offset, Some(102));
    let batch2 = vec![
        relay_transport::TelegramPollUpdate {
            update_id: 100,
            callback_query: None,
            message: Some(make_tg_msg(123_456, 1, "/mission Should be skipped 100")),
        },
        relay_transport::TelegramPollUpdate {
            update_id: 101,
            callback_query: None,
            message: Some(make_tg_msg(123_456, 2, "/mission Should be skipped 101")),
        },
        relay_transport::TelegramPollUpdate {
            update_id: 102,
            callback_query: None,
            message: Some(make_tg_msg(123_456, 3, "/help")),
        },
    ];
    let processed2 = process_telegram_poll_updates(
        &rt,
        &client,
        "",
        &token_fp,
        &mut restarted_offset,
        batch2,
    )
    .await;
    assert_eq!(processed2, 1, "updates < persisted offset must be skipped");
    assert_eq!(restarted_offset, Some(103));
    assert_eq!(load_persisted_telegram_offset(&rt.db, &token_fp), Some(103));

    // Confirm skipped /mission updates did NOT create any missions!
    assert!(rt
        .db
        .list_missions(&MissionListFilter {
            include_terminal: true,
            ..Default::default()
        })
        .unwrap()
        .is_empty());

    let _ = fs::remove_dir_all(&dir);
}
