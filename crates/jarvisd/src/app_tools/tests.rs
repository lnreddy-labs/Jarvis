use super::integrations::sync_mcp_on_thread;
use super::*;
use crate::bus::EventBus;
use crate::db::Database;
use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
use crate::mcp_store::McpStore;
use crate::wiki::KnowledgeBase;
use async_trait::async_trait;
use chrono::Utc;
use jarvis_core::config::McpServerConfig;
use jarvis_core::{
    BudgetBreachInfo, BudgetDimension, HarnessCapabilities, HarnessToolSummary, JarvisConfig,
    MissionStatus,
};
use std::fs;
use std::time::Duration;
use tokio::sync::mpsc;

struct DummyHarness;

#[async_trait]
impl AgentHarness for DummyHarness {
    fn name(&self) -> &str {
        "copilot"
    }
    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            filesystem: false,
            shell: false,
            mcp: false,
            subagents: false,
            streaming: false,
            approvals: false,
            clarifications: false,
            infinite_sessions: false,
        }
    }
    async fn list_builtin_tools(&self) -> Result<Vec<HarnessToolSummary>> {
        Ok(Vec::new())
    }
    async fn send_turn(
        &self,
        req: HarnessTurnRequest,
        _tx: mpsc::UnboundedSender<HarnessEvent>,
    ) -> Result<HarnessTurnResult> {
        Ok(HarnessTurnResult {
            session_id: req.session_id,
            content: "ok".to_string(),
            reasoning_text: None,
            already_committed: false,
            tool_executions: Vec::new(),
        })
    }
    async fn respond_permission(&self, _: &str, _: bool, _: &str, _: Option<String>) -> Result<()> {
        Ok(())
    }
    async fn configure_session(&self, _: &str, _: Option<&str>, _: Option<&str>) -> Result<()> {
        Ok(())
    }
    async fn respond_user_input(&self, _: &str, _: String, _: bool, _: bool) -> Result<()> {
        Ok(())
    }
    async fn respond_tool_invocation(
        &self,
        _: &str,
        _: bool,
        _: String,
        _: Option<String>,
    ) -> Result<()> {
        Ok(())
    }
    async fn cancel_session(&self, _: &str, _: Option<&str>) -> Result<()> {
        Ok(())
    }
    async fn delete_session(&self, _: &str) -> Result<()> {
        Ok(())
    }
}

struct TestDir(PathBuf);
impl TestDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("jarvis-app-tools-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&p).expect("create test temp dir");
        Self(p)
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn make_test_runtime() -> (TestDir, Arc<AgentRuntime>, AppToolCallContext) {
    let dir = TestDir::new();
    let mut cfg = JarvisConfig::default();
    cfg.daemon.db_path = dir.path().join("jarvis.db").to_string_lossy().to_string();
    cfg.daemon.agents_dir = dir.path().join("agents").to_string_lossy().to_string();
    cfg.daemon.mcp_config_path = dir.path().join("mcp.json").to_string_lossy().to_string();
    cfg.daemon.knowledge_dir = dir.path().join("knowledge").to_string_lossy().to_string();

    let jarvis_dir = dir.path().join("agents").join("jarvis");
    fs::create_dir_all(&jarvis_dir).unwrap();
    let jarvis_md = "---\nid: jarvis\nname: Jarvis\nversion: 1.0.0\ndescription: Primary assistant\nenabled: true\ntriggers:\n  - type: manual\n---\n\n# Jarvis\n";
    fs::write(jarvis_dir.join("AGENT.md"), jarvis_md).unwrap();

    let db = Arc::new(Database::open(&dir.path().join("jarvis.db")).unwrap());
    let bus = Arc::new(EventBus::new(db.clone(), 3));
    let mcp_store =
        Arc::new(McpStore::load_or_migrate(dir.path().join("mcp.json"), &[]).unwrap());
    let kb = Arc::new(KnowledgeBase::open(dir.path().join("knowledge")).unwrap());
    let agents = jarvis_core::agent::load_agents_from_dir(&dir.path().join("agents")).unwrap();
    let harness: Arc<dyn AgentHarness> = Arc::new(DummyHarness);
    let rt = Arc::new(AgentRuntime::new(
        cfg,
        db.clone(),
        bus,
        harness,
        mcp_store,
        kb,
        agents,
    ));
    rt.register_tool_executor(Arc::new(AppToolRegistry::new(Arc::clone(&rt))));
    let thread = db.create_thread("jarvis", "Main Thread").unwrap();
    let run = db
        .create_run("jarvis", &thread.id, "corr-1", "test")
        .unwrap();
    let ctx = AppToolCallContext {
        agent_id: "jarvis".to_string(),
        thread_id: thread.id,
        run_id: run.id,
        mission_id: None,
        correlation: jarvis_core::CorrelationContext::root(),
    };
    (dir, rt, ctx)
}

fn specs_for_agent(rt: &Arc<AgentRuntime>, agent: &AgentDefinition) -> Vec<HarnessCustomToolSpec> {
    let spec = resolve_for_agent(
        agent,
        None,
        None,
        &[],
        &[],
        PathBuf::from("."),
        &MissionBudget::standard(),
        false,
        false,
    );
    AppToolRegistry::new(Arc::clone(rt)).specs_for_spec(&spec)
}

#[tokio::test]
async fn automation_lifecycle_and_thread_listing() {
    let (_dir, rt, ctx) = make_test_runtime();

    // Create automation
    let created = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_upsert_automation",
        &json!({
            "name": "Morning Digest",
            "description": "Summarize open work every weekday at 9am UTC",
            "instructions": "# Morning Digest\nReview recent runs and summarize priorities.",
            "triggers": [
                { "type": "cron", "expression": "0 9 * * 1-5" },
                { "type": "manual" }
            ],
            "enabled": true
        }),
    )
    .await
    .expect("create automation");
    assert_eq!(created["action"], "created");
    assert_eq!(created["automation"]["id"], "morning-digest");
    assert_eq!(created["automation"]["enabled"], true);

    // List agents reflects new automation
    let agents = execute_app_tool(&rt, &ctx, "jarvis_list_agents", &json!({}))
        .await
        .expect("list agents");
    assert_eq!(agents["total_agents"], 2);
    assert_eq!(agents["automations_count"], 1);

    // Toggle off
    let toggled = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_toggle_automation",
        &json!({ "id": "morning-digest", "enabled": false }),
    )
    .await
    .expect("toggle automation");
    assert_eq!(toggled["automation"]["enabled"], false);

    // Partial update preserves instructions & updates description
    let updated = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_upsert_automation",
        &json!({
            "id": "morning-digest",
            "description": "Updated weekday digest"
        }),
    )
    .await
    .expect("update automation");
    assert_eq!(updated["action"], "updated");
    assert_eq!(updated["automation"]["description"], "Updated weekday digest");
    assert!(updated["automation"]["instructions"]
        .as_str()
        .unwrap()
        .contains("Morning Digest"));

    // Threads list includes current active thread
    let threads = execute_app_tool(&rt, &ctx, "jarvis_list_threads", &json!({}))
        .await
        .expect("list threads");
    assert_eq!(threads["returned_count"], 1);
    assert_eq!(threads["threads"][0]["is_current_thread"], true);
    assert_eq!(threads["threads"][0]["is_active"], true);

    // Delete automation
    let deleted = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_delete_automation",
        &json!({ "id": "morning-digest" }),
    )
    .await
    .expect("delete automation");
    assert_eq!(deleted["deleted"], true);
}

#[tokio::test]
async fn mcp_and_memory_kb_lifecycle() {
    let (_dir, rt, ctx) = make_test_runtime();

    // Add MCP server and attach to current thread
    let added = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_manage_mcp",
        &json!({
            "action": "add",
            "name": "github",
            "command": "npx",
            "args": ["-y", "@modelcontextprotocol/server-github"],
            "env": { "GITHUB_TOKEN": "${env:GITHUB_TOKEN}", "RAW_SECRET": "super-secret" },
            "apply_to_current_thread": true
        }),
    )
    .await
    .expect("add mcp");
    assert_eq!(added["server"]["name"], "github");
    assert_eq!(added["server"]["env"]["GITHUB_TOKEN"], "${env:GITHUB_TOKEN}");
    assert_eq!(added["server"]["env"]["RAW_SECRET"], "[REDACTED]");

    // List MCPs confirms enabled_on_current_thread
    let listed = execute_app_tool(&rt, &ctx, "jarvis_list_mcps", &json!({}))
        .await
        .expect("list mcps");
    assert_eq!(listed["total_servers"], 1);
    assert_eq!(listed["servers"][0]["enabled_on_current_thread"], true);

    // Save atomic memory + write KB page + write Layer-3 playbook + unified search
    let saved = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_memory_save",
        &json!({
            "key": "pref.language",
            "value": "User strongly prefers Rust and concise bullet summaries"
        }),
    )
    .await
    .expect("save memory");
    assert_eq!(saved["saved"], true);

    let kb_written = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_kb_write",
        &json!({
            "path": "wiki/projects/jarvis-control-plane.md",
            "content": "---\ntitle: Jarvis Control Plane\nsummary: Local-first AI control plane in Rust\ntags: [rust, jarvis]\n---\n\n# Jarvis Control Plane\n\nBuilt with Rust and [[overview]].\n",
            "log_note": "documented architecture"
        }),
    )
    .await
    .expect("kb write");
    assert_eq!(kb_written["saved"], true);
    assert_eq!(
        kb_written["broken_outbound_links"].as_array().unwrap().len(),
        0
    );

    // Layer-3 playbook page is categorized under "playbooks"
    let playbook = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_kb_write",
        &json!({
            "path": "wiki/playbooks/vuln-triage.md",
            "content": "---\ntitle: Vuln Triage Playbook\nsummary: False-positive heuristics for Wiz/ArmorCode\ntags: [playbook, security]\n---\n\n# Vuln Triage Playbook\n\nIgnore dev-only container base image advisories.\n"
        }),
    )
    .await
    .expect("kb write playbook");
    assert_eq!(playbook["category"], "playbooks");

    let playbooks_ov = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_kb_overview",
        &json!({ "category": "playbooks", "include_index": false }),
    )
    .await
    .expect("kb overview playbooks");
    assert_eq!(playbooks_ov["playbooks_count"], 1);
    assert_eq!(playbooks_ov["wiki_pages"].as_array().unwrap().len(), 1);
    assert_eq!(playbooks_ov["wiki_pages"][0]["category"], "playbooks");

    // Multi-word tokenized unified search finds both atomic memory and KB page
    let hits = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_memory_search",
        &json!({ "query": "rust preferences", "include_kb": true }),
    )
    .await
    .expect("memory search");
    assert!(hits["memories"].as_array().unwrap().len() >= 1);
    assert!(hits["kb_hits"].as_array().unwrap().len() >= 1);

    // Lint passes cleanly
    let lint = execute_app_tool(&rt, &ctx, "jarvis_kb_lint", &json!({}))
        .await
        .expect("kb lint");
    assert_eq!(lint["report"]["broken_links"].as_array().unwrap().len(), 0);

    // Delete atomic memory by key
    let del_mem = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_memory_delete",
        &json!({ "key": "pref.language", "scope": "global" }),
    )
    .await
    .expect("delete memory");
    assert_eq!(del_mem["deleted"], true);
}

#[tokio::test]
async fn control_plane_approval_policy_gates_mcp_and_permission_changes() {
    let (_dir, rt, ctx) = make_test_runtime();

    rt.mcp_store
        .add_server(McpServerConfig {
            name: "time".to_string(),
            transport_type: Some("stdio".to_string()),
            command: "uvx".to_string(),
            args: vec!["mcp-server-time".to_string()],
            url: None,
            headers: HashMap::new(),
            env: HashMap::new(),
            cwd: None,
            tools: Vec::new(),
            timeout_ms: None,
            description: None,
            category: None,
            enabled: false,
        })
        .expect("seed disabled time mcp");
    rt.mcp_store
        .add_server(McpServerConfig {
            name: "fetch".to_string(),
            transport_type: Some("stdio".to_string()),
            command: "uvx".to_string(),
            args: vec!["mcp-server-fetch".to_string()],
            url: None,
            headers: HashMap::new(),
            env: HashMap::new(),
            cwd: None,
            tools: Vec::new(),
            timeout_ms: None,
            description: None,
            category: None,
            enabled: true,
        })
        .expect("seed enabled fetch mcp");
    sync_mcp_on_thread(&rt, &ctx.thread_id, "fetch", true).expect("attach fetch to thread");

    // Read-only listing is never gated
    assert!(app_tool_approval_reason(&rt, &ctx, "jarvis_list_mcps", &json!({})).is_none());

    // Probing an already-enabled & thread-attached MCP is frictionless
    assert!(app_tool_approval_reason(
        &rt,
        &ctx,
        "jarvis_manage_mcp",
        &json!({ "action": "check", "name": "fetch" })
    )
    .is_none());

    // Probing a disabled MCP IS gated
    let check_disabled = app_tool_approval_reason(
        &rt,
        &ctx,
        "jarvis_manage_mcp",
        &json!({ "action": "check", "name": "time" }),
    );
    assert!(check_disabled.is_some());

    // Toggling, adding, or updating an MCP is ALWAYS gated
    let toggle_reason = app_tool_approval_reason(
        &rt,
        &ctx,
        "jarvis_manage_mcp",
        &json!({
            "action": "toggle",
            "name": "time",
            "enabled": true,
            "apply_to_current_thread": true
        }),
    )
    .expect("toggle must require approval");
    assert!(toggle_reason.contains("Enable MCP server `time`"));
    assert!(app_tool_approval_reason(
        &rt,
        &ctx,
        "jarvis_manage_mcp",
        &json!({ "action": "add", "name": "new-srv", "command": "npx" })
    )
    .is_some());
    assert!(app_tool_approval_reason(
        &rt,
        &ctx,
        "jarvis_manage_mcp",
        &json!({ "action": "update", "name": "fetch", "description": "updated" })
    )
    .is_some());

    // Thread rename is frictionless, but attaching MCPs or changing permission_mode is gated
    assert!(app_tool_approval_reason(
        &rt,
        &ctx,
        "jarvis_manage_thread",
        &json!({ "action": "update", "title": "Renamed Thread" })
    )
    .is_none());
    let attach_reason = app_tool_approval_reason(
        &rt,
        &ctx,
        "jarvis_manage_thread",
        &json!({ "action": "update", "enabled_mcp_servers": ["fetch", "time"] }),
    )
    .expect("attaching mcp via manage_thread must require approval");
    assert!(attach_reason.contains("time"));

    let perm_reason = app_tool_approval_reason(
        &rt,
        &ctx,
        "jarvis_manage_thread",
        &json!({ "action": "update", "permission_mode": "allow-all" }),
    )
    .expect("changing permission_mode must require approval");
    assert!(perm_reason.contains("allow-all"));

    // Destructive deletes remain gated (including protected personal/raw KB pages)
    for (tool, args) in [
        ("jarvis_delete_mcp", json!({ "name": "time" })),
        ("jarvis_delete_thread", json!({ "thread_id": "t-1" })),
        ("jarvis_delete_automation", json!({ "id": "a-1" })),
        ("jarvis_kb_delete", json!({ "path": "wiki/preferences/work-style.md" })),
        ("jarvis_kb_delete", json!({ "path": "raw/2026-12-27-notes.md" })),
    ] {
        assert!(
            app_tool_approval_reason(&rt, &ctx, tool, &args).is_some(),
            "{tool} ({args}) must require approval"
        );
    }

    // Shared Wiki deletions are recoverable soft-deletes (moved to .trash/) and autonomous
    assert!(
        app_tool_approval_reason(
            &rt,
            &ctx,
            "jarvis_kb_delete",
            &json!({ "path": "wiki/concepts/obsolete.md" }),
        )
        .is_none(),
        "shared Wiki soft-delete should not require an approval modal"
    );
}

#[tokio::test]
async fn harness_app_tool_approval_gate_blocks_reject_and_runs_approve() {
    let (_dir, rt, ctx) = make_test_runtime();

    rt.mcp_store
        .add_server(McpServerConfig {
            name: "time".to_string(),
            transport_type: Some("stdio".to_string()),
            command: "uvx".to_string(),
            args: vec!["mcp-server-time".to_string()],
            url: None,
            headers: HashMap::new(),
            env: HashMap::new(),
            cwd: None,
            tools: Vec::new(),
            timeout_ms: None,
            description: None,
            category: None,
            enabled: false,
        })
        .expect("seed disabled time mcp");

    // 1. Rejection leaves `time` disabled and returns explicit rejection error to LLM
    let rt_call = Arc::clone(&rt);
    let ctx_call = ctx.clone();
    let reject_task = tokio::spawn(async move {
        rt_call
            .execute_harness_app_tool(
                &ctx_call,
                "jarvis_manage_mcp",
                &json!({
                    "action": "toggle",
                    "name": "time",
                    "enabled": true,
                    "apply_to_current_thread": true
                }),
                1,
            )
            .await
    });

    let mut approval_id = None;
    for _ in 0..40 {
        let pending = rt.db.list_approvals(true).unwrap();
        if let Some(a) = pending.first() {
            approval_id = Some(a.id.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let aid = approval_id.expect("approval should be created for toggle");
    rt.resolve_approval(&aid, false, "once", Some("Keep time off".to_string()))
        .await
        .expect("reject approval");

    let (ok, text, err) = reject_task.await.expect("join reject task");
    assert!(!ok);
    assert!(text.contains("Rejected by user"));
    assert!(text.contains("Keep time off"));
    assert_eq!(err.as_deref(), Some("Rejected by user"));
    assert!(
        !rt.mcp_store.get("time").unwrap().enabled,
        "time MCP must remain disabled after rejection"
    );

    // 2. Approval enables `time` and attaches it to the thread
    let rt_call2 = Arc::clone(&rt);
    let ctx_call2 = ctx.clone();
    let approve_task = tokio::spawn(async move {
        rt_call2
            .execute_harness_app_tool(
                &ctx_call2,
                "jarvis_manage_mcp",
                &json!({
                    "action": "toggle",
                    "name": "time",
                    "enabled": true,
                    "apply_to_current_thread": true
                }),
                2,
            )
            .await
    });

    let mut approval_id2 = None;
    for _ in 0..40 {
        let pending = rt.db.list_approvals(true).unwrap();
        if let Some(a) = pending.first() {
            approval_id2 = Some(a.id.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let aid2 = approval_id2.expect("second approval should be created");
    rt.resolve_approval(&aid2, true, "once", None)
        .await
        .expect("approve approval");

    let (ok2, text2, err2) = approve_task.await.expect("join approve task");
    assert!(ok2, "expected approval execution to succeed, got: {text2}");
    assert!(err2.is_none());
    assert!(
        rt.mcp_store.get("time").unwrap().enabled,
        "time MCP should be enabled after approval"
    );
    let thread = rt.db.get_thread(&ctx.thread_id).unwrap().unwrap();
    assert!(thread.enabled_mcp_servers.iter().any(|m| m == "time"));
}

#[tokio::test]
async fn teams_notification_tool_gates_approval_and_posts_adaptive_card() {
    use axum::{routing::post, Json, Router};
    use tokio::sync::Mutex as TokioMutex;

    let (_dir, rt, ctx) = make_test_runtime();

    // 1. Approval gating is enforced by default
    let reason = app_tool_approval_reason(
        &rt,
        &ctx,
        "jarvis_send_teams_notification",
        &json!({
            "title": "Deploy Ready",
            "summary": "Release v1.2 passed all checks."
        }),
    )
    .expect("Teams notification must require approval by default");
    assert!(reason.contains("Deploy Ready"));
    assert!(reason.contains("Release v1.2"));

    // 2. Unconfigured webhook returns a clear actionable error
    let err = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_send_teams_notification",
        &json!({
            "title": "Deploy Ready",
            "summary": "Release v1.2 passed all checks."
        }),
    )
    .await
    .expect_err("should fail cleanly when TEAMS_WEBHOOK_URL is not configured");
    assert!(err.to_string().contains("TEAMS_WEBHOOK_URL"));

    // 3. Spin up a local mock Teams webhook receiver
    let captured: Arc<TokioMutex<Option<Value>>> = Arc::new(TokioMutex::new(None));
    let captured_clone = Arc::clone(&captured);
    let app = Router::new().route(
        "/webhook",
        post(move |Json(payload): Json<Value>| {
            let captured = Arc::clone(&captured_clone);
            async move {
                *captured.lock().await = Some(payload);
                axum::http::StatusCode::OK
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock webhook listener");
    let addr = listener.local_addr().expect("mock webhook addr");
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let webhook_url = format!("http://{addr}/webhook");
    rt.secrets
        .set_secret("TEAMS_WEBHOOK_URL", &webhook_url, "notifications", "test webhook")
        .expect("store test webhook in secret store");

    // 4. jarvis_system_status reports teams_webhook_configured = true without leaking URL
    let status = execute_app_tool(&rt, &ctx, "jarvis_system_status", &json!({}))
        .await
        .expect("system status");
    assert_eq!(status["notifications"]["teams_webhook_configured"], true);
    assert!(!status.to_string().contains(&webhook_url));

    // 5. Executing jarvis_send_teams_notification posts an Adaptive Card v1.4 payload
    let out = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_send_teams_notification",
        &json!({
            "title": "Deploy Ready",
            "summary": "Release v1.2 passed all checks.",
            "severity": "success",
            "facts": [
                { "title": "Env", "value": "Staging" }
            ]
        }),
    )
    .await
    .expect("send teams notification should succeed");

    assert_eq!(out["sent"], true);
    assert_eq!(out["format"], "adaptive_card");
    assert!(!out.to_string().contains(&webhook_url));

    let posted = captured
        .lock()
        .await
        .clone()
        .expect("mock webhook should have received payload");
    let card = &posted["attachments"][0]["content"];
    assert_eq!(card["type"], "AdaptiveCard");
    assert_eq!(card["version"], "1.4");
    assert_eq!(card["body"][0]["text"], "Deploy Ready");
    assert_eq!(card["body"][0]["color"], "good");
    assert_eq!(card["body"][1]["text"], "Release v1.2 passed all checks.");
    assert_eq!(card["body"][2]["facts"][0]["title"], "Env");
    assert_eq!(card["body"][2]["facts"][0]["value"], "Staging");
    assert_eq!(card["actions"][0]["type"], "Action.OpenUrl");
    assert!(card["actions"][0]["url"]
        .as_str()
        .unwrap_or("")
        .contains(&ctx.thread_id));

    server_handle.abort();
}

#[tokio::test]
async fn swarm_app_tools_create_add_post_read_and_stop_lifecycle() {
    let (_dir, rt, ctx) = make_test_runtime();

    let created = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_swarm_create",
        &json!({
            "title": "Test Swarm",
            "goal": "Ship parallel modules"
        }),
    )
    .await
    .expect("jarvis_swarm_create");
    let swarm_id = created["swarm"]["id"]
        .as_str()
        .expect("swarm id")
        .to_string();
    assert_eq!(created["swarm"]["title"], "Test Swarm");
    assert_eq!(created["messages"].as_array().unwrap().len(), 1);

    let added = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_swarm_add_worker",
        &json!({
            "swarm_id": swarm_id,
            "roster_name": "Backend",
            "role": "Backend Dev",
            "workspace_mode": "inherit",
            "brief": "Implement API routes"
        }),
    )
    .await
    .expect("jarvis_swarm_add_worker");
    let worker_id = added["worker"]["id"]
        .as_str()
        .expect("worker id")
        .to_string();
    assert_eq!(added["worker"]["roster_name"], "backend");

    let posted = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_swarm_post",
        &json!({
            "swarm_id": swarm_id,
            "sender": "coordinator",
            "content": "@backend prioritize tests",
            "kind": "update"
        }),
    )
    .await
    .expect("jarvis_swarm_post");
    assert!(posted["message"]["seq"].as_i64().unwrap() >= 3);

    let board = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_swarm_read_board",
        &json!({
            "swarm_id": swarm_id,
            "since_seq": 1
        }),
    )
    .await
    .expect("jarvis_swarm_read_board");
    assert!(board["messages"].as_array().unwrap().len() >= 2);
    assert_eq!(board["swarm"]["workers"].as_array().unwrap().len(), 1);

    let stopped = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_swarm_stop_worker",
        &json!({
            "swarm_id": swarm_id,
            "worker_id": worker_id
        }),
    )
    .await
    .expect("jarvis_swarm_stop_worker");
    assert_eq!(stopped["worker"]["status"], "stopped");
}

#[tokio::test]
async fn swarm_read_worker_and_update_status_tools() {
    let (_dir, rt, ctx) = make_test_runtime();

    let created = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_swarm_create",
        &json!({
            "title": "Deep Inspection Swarm",
            "goal": "Verify worker transcript reading and completion"
        }),
    )
    .await
    .expect("jarvis_swarm_create");
    let swarm_id = created["swarm"]["id"]
        .as_str()
        .expect("swarm id")
        .to_string();

    let worker_thread = rt
        .db
        .create_thread("jarvis", "[Swarm] Deep Inspection · @analyst")
        .expect("worker thread");
    let worker = rt
        .db
        .add_swarm_worker(
            &swarm_id,
            "analyst",
            "jarvis",
            "Code Analyst",
            None,
            "inherit",
            None,
            &worker_thread.id,
        )
        .expect("add worker");

    rt.db
        .append_message(
            &worker.thread_id,
            "tool",
            "read 120 lines",
            Some("read_file".to_string()),
            Some(json!({ "path": "crates/jarvisd/src/swarm.rs", "success": true })),
        )
        .expect("append tool msg");
    rt.db
        .append_message_with_agent(
            &worker.thread_id,
            "assistant",
            "[done] Verified all swarm invariants.",
            Some("jarvis".to_string()),
            Some("Checked DB schema and wakeup flow.".to_string()),
            None,
            None,
        )
        .expect("append assistant msg");

    let inspected = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_swarm_read_worker",
        &json!({
            "swarm_id": swarm_id,
            "worker": "@analyst",
            "limit": 20
        }),
    )
    .await
    .expect("jarvis_swarm_read_worker");

    assert_eq!(inspected["worker"]["roster_name"], "analyst");
    assert_eq!(inspected["worker"]["role"], "Code Analyst");
    assert_eq!(inspected["worker"]["thread_id"], worker.thread_id);
    let msgs = inspected["messages"].as_array().expect("messages array");
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0]["role"], "tool");
    assert_eq!(msgs[0]["tool_calls"][0]["tool_name"], "read_file");
    assert_eq!(msgs[1]["role"], "assistant");
    assert_eq!(msgs[1]["content"], "[done] Verified all swarm invariants.");
    assert_eq!(
        msgs[1]["reasoning_text"],
        "Checked DB schema and wakeup flow."
    );

    let updated = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_swarm_update_status",
        &json!({
            "swarm_id": swarm_id,
            "status": "completed"
        }),
    )
    .await
    .expect("jarvis_swarm_update_status");
    assert_eq!(updated["swarm"]["status"], "completed");

    let jarvis_agent = rt.get_agent("jarvis").expect("jarvis agent");
    let jarvis_specs = specs_for_agent(&rt, &jarvis_agent);
    let jarvis_tools: Vec<String> = jarvis_specs.iter().map(|s| s.name.clone()).collect();
    assert!(jarvis_tools.iter().any(|t| t == "jarvis_swarm_read_worker"));
    assert!(jarvis_tools.iter().any(|t| t == "jarvis_swarm_update_status"));
    assert!(jarvis_tools.iter().any(|t| t == "jarvis_swarm_worktree_diff"));
    assert!(jarvis_tools.iter().any(|t| t == "jarvis_swarm_merge_worktree"));
    assert!(jarvis_tools.iter().any(|t| t == "jarvis_swarm_set_worker_model"));
    let merge_spec = jarvis_specs
        .iter()
        .find(|s| s.name == "jarvis_swarm_merge_worktree")
        .expect("merge spec");
    assert!(
        !merge_spec.skip_permission,
        "merge tool must require permission"
    );

    let switched = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_swarm_set_worker_model",
        &json!({
            "swarm_id": swarm_id,
            "worker": "@analyst",
            "model": "claude-sonnet-4.5",
            "reason": "better code review"
        }),
    )
    .await
    .expect("jarvis_swarm_set_worker_model");
    assert_eq!(switched["worker"]["model"], "claude-sonnet-4.5");

    let mut worker_agent = jarvis_agent.clone();
    worker_agent.meta.id = "specialist-reviewer".to_string();
    worker_agent.meta.tools.clear();
    let worker_tools: Vec<String> = specs_for_agent(&rt, &worker_agent)
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert!(worker_tools.iter().any(|t| t == "jarvis_swarm_read_worker"));
    assert!(worker_tools.iter().any(|t| t == "jarvis_swarm_worktree_diff"));
    assert!(!worker_tools.iter().any(|t| t == "jarvis_swarm_update_status"));
    assert!(!worker_tools.iter().any(|t| t == "jarvis_swarm_merge_worktree"));
    assert!(!worker_tools.iter().any(|t| t == "jarvis_swarm_set_worker_model"));
}

#[tokio::test]
async fn task_tools_lifecycle_and_visibility() {
    let (_dir, rt, ctx) = make_test_runtime();

    let created = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_create_tasks",
        &json!({
            "tasks": [
                {
                    "title": "Finalize Q4 budget",
                    "priority": "high",
                    "due_at": "2026-12-25",
                    "project": "Finance",
                    "tags": ["budget"]
                },
                {
                    "title": "Buy coffee beans",
                    "priority": "low"
                }
            ]
        }),
    )
    .await
    .expect("bulk jarvis_create_tasks");
    assert_eq!(created["count"], 2);
    assert_eq!(created["created"][0]["source_thread_id"], ctx.thread_id);

    let single = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_create_tasks",
        &json!({
            "title": "Call dentist",
            "priority": "medium"
        }),
    )
    .await
    .expect("single jarvis_create_tasks");
    assert_eq!(single["count"], 1);

    let listed = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_list_tasks",
        &json!({ "status": "open" }),
    )
    .await
    .expect("jarvis_list_tasks");
    assert_eq!(listed["summary"]["open"], 3);
    assert_eq!(listed["summary"]["no_due_date"], 2);
    assert_eq!(listed["tasks"].as_array().unwrap().len(), 3);

    let updated = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_update_task",
        &json!({
            "id_or_title": "Q4 budget",
            "status": "in_progress",
            "snooze_minutes": 45
        }),
    )
    .await
    .expect("jarvis_update_task");
    assert_eq!(updated["task"]["status"], "in_progress");
    assert!(updated["task"]["remind_at"].is_string());

    let deleted = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_delete_task",
        &json!({ "id_or_title": "Buy coffee beans" }),
    )
    .await
    .expect("jarvis_delete_task");
    assert_eq!(deleted["deleted"], true);

    let after_delete = execute_app_tool(&rt, &ctx, "jarvis_list_tasks", &json!({}))
        .await
        .expect("list after delete");
    assert_eq!(after_delete["summary"]["open"], 2);

    let jarvis_agent = rt.get_agent("jarvis").expect("jarvis");
    let jarvis_tools: Vec<String> = specs_for_agent(&rt, &jarvis_agent)
        .into_iter()
        .map(|s| s.name)
        .collect();
    for name in [
        "jarvis_create_tasks",
        "jarvis_list_tasks",
        "jarvis_update_task",
        "jarvis_delete_task",
    ] {
        assert!(jarvis_tools.iter().any(|t| t == name), "missing {name}");
    }

    let mut specialist = jarvis_agent.clone();
    specialist.meta.id = "daily-briefing".to_string();
    specialist.meta.tools.clear();
    let specialist_tools: Vec<String> = specs_for_agent(&rt, &specialist)
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert!(specialist_tools.iter().any(|t| t == "jarvis_list_tasks"));
    assert!(!specialist_tools.iter().any(|t| t == "jarvis_delete_task"));
}

#[tokio::test]
async fn emit_event_validates_topics_matches_subscribers_and_enforces_hops() {
    let (_dir, rt, ctx) = make_test_runtime();

    let jarvis_agent = rt.get_agent("jarvis").expect("jarvis");
    assert!(specs_for_agent(&rt, &jarvis_agent)
        .iter()
        .any(|s| s.name == "jarvis_emit_event" && s.skip_permission));
    let mut specialist = jarvis_agent.clone();
    specialist.meta.id = "watcher".to_string();
    specialist.meta.tools.clear();
    assert!(specs_for_agent(&rt, &specialist)
        .iter()
        .any(|s| s.name == "jarvis_emit_event"));

    let _ = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_upsert_automation",
        &json!({
            "id": "oncall-responder",
            "name": "OnCall Responder",
            "description": "Handles prod alerts",
            "instructions": "Investigate prod alerts",
            "triggers": [{ "type": "event", "topic": "alert.prod.*" }],
            "enabled": true
        }),
    )
    .await
    .expect("create oncall-responder");

    let _ = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_upsert_automation",
        &json!({
            "id": "paused-responder",
            "name": "Paused Responder",
            "description": "Disabled subscriber",
            "instructions": "Should not match",
            "triggers": [{ "type": "event", "topic": "alert.**" }],
            "enabled": false
        }),
    )
    .await
    .expect("create paused-responder");

    let emitted = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_emit_event",
        &json!({
            "topic": " Alert.Prod.Anomaly ",
            "summary": "p99 latency spiked above 2s",
            "external_id": "inc-404",
            "payload": { "severity": "sev1" }
        }),
    )
    .await
    .expect("emit custom event");
    assert_eq!(emitted["emitted"], true);
    assert_eq!(emitted["topic"], "alert.prod.anomaly");
    assert_eq!(emitted["matched_agents"], json!(["oncall-responder"]));
    let event_id = emitted["event_id"].as_str().expect("event_id");

    let stored = rt
        .db
        .list_events(20)
        .expect("list events")
        .into_iter()
        .find(|e| e.id == event_id)
        .expect("persisted event");
    assert_eq!(stored.topic, "alert.prod.anomaly");
    assert_eq!(stored.payload["severity"], "sev1");
    assert_eq!(stored.payload["external_id"], "inc-404");
    assert_eq!(stored.payload["summary"], "p99 latency spiked above 2s");

    for bad_topic in [
        "control_plane.foo",
        "swarm.x",
        "task.created",
        "agent.coder.completed",
        "thread.updated",
        "approval.requested",
        "clarification.asked",
        "bad topic!",
        "..leading",
    ] {
        let err = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_emit_event",
            &json!({ "topic": bad_topic }),
        )
        .await
        .expect_err(&format!("expected error for `{bad_topic}`"));
        assert!(!err.to_string().is_empty());
    }

    let mut hop_ctx = ctx.clone();
    hop_ctx.correlation.hop_count = rt.guardrails_config().max_event_hops;
    let hop_err = execute_app_tool(
        &rt,
        &hop_ctx,
        "jarvis_emit_event",
        &json!({ "topic": "alert.prod.loop" }),
    )
    .await
    .expect_err("hop limit must be enforced");
    assert!(hop_err.to_string().contains("max_event_hops"));
}

// ---------------------------------------------------------------------------
// Wave 2B Tests: 7 Mission Tools, Anti-Sprawl, Guided Workforce, PolicyEngine
// ---------------------------------------------------------------------------

#[tokio::test]
async fn mission_tools_full_lifecycle_and_idempotency() {
    let (_dir, rt, ctx) = make_test_runtime();

    // Verify all 7 jarvis_mission_* tools are registered for Jarvis
    let jarvis = rt.get_agent("jarvis").unwrap();
    let specs = specs_for_agent(&rt, &jarvis);
    for tool in [
        "jarvis_mission_create",
        "jarvis_mission_get",
        "jarvis_mission_list",
        "jarvis_mission_resume",
        "jarvis_mission_cancel",
        "jarvis_mission_complete",
        "jarvis_mission_record_deliverable",
    ] {
        assert!(
            specs.iter().any(|s| s.name == tool),
            "missing mission tool `{tool}`"
        );
    }

    // 1. Create mission with budget_profile + idempotency_key
    let created = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_mission_create",
        &json!({
            "title": "Security Audit",
            "goal": "Audit API auth middleware and produce report",
            "budget_profile": "quick",
            "autonomy_tier": "recommend",
            "idempotency_key": "audit-2026-12-23"
        }),
    )
    .await
    .expect("create mission");
    assert_eq!(created["deduplicated"], false);
    assert_eq!(created["mission"]["status"], "running");
    assert_eq!(created["mission"]["budget"]["profile"], "quick");
    assert_eq!(created["mission"]["budget"]["max_tool_calls"], 20);
    let mission_id = created["mission"]["id"].as_str().unwrap().to_string();

    // 2. Duplicate create with same idempotency_key deduplicates
    let dedup = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_mission_create",
        &json!({
            "title": "Security Audit",
            "goal": "Audit API auth middleware and produce report",
            "idempotency_key": "audit-2026-12-23"
        }),
    )
    .await
    .expect("dedup create mission");
    assert_eq!(dedup["deduplicated"], true);
    assert_eq!(dedup["mission"]["id"], mission_id);

    // 3. Record deliverable
    let del = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_mission_record_deliverable",
        &json!({
            "mission_id": mission_id,
            "title": "Auth Findings Report",
            "kind": "markdown_report",
            "summary": "Zero critical auth issues found",
            "content": "# Auth Audit\n\nAll endpoints enforce bearer auth."
        }),
    )
    .await
    .expect("record deliverable");
    assert_eq!(del["deliverable"]["title"], "Auth Findings Report");
    assert_eq!(del["deliverable"]["kind"], "markdown_report");

    // 4. Get & List missions
    let got = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_mission_get",
        &json!({ "mission_id": mission_id }),
    )
    .await
    .expect("get mission");
    assert_eq!(got["mission"]["deliverable_count"], 1);
    assert_eq!(got["deliverables"].as_array().unwrap().len(), 1);

    let listed = execute_app_tool(&rt, &ctx, "jarvis_mission_list", &json!({}))
        .await
        .expect("list missions");
    assert_eq!(listed["count"], 1);

    // 5. Simulate budget pause -> resume requires PolicyEngine gate + raised budget_override
    let breach = BudgetBreachInfo {
        dimension: BudgetDimension::ToolCalls,
        limit: 20.0,
        observed: 20.0,
        run_id: Some(ctx.run_id.clone()),
        triggered_at: Utc::now(),
    };
    rt.db
        .transition_mission_status(
            &mission_id,
            MissionStatus::PausedBudget,
            Some(Some("Tool call cap reached")),
            Some(Some(&breach)),
            None,
            None,
        )
        .expect("pause for budget");

    // PolicyEngine gate MUST require approval for resuming paused_budget
    let resume_gate = app_tool_approval_reason(
        &rt,
        &ctx,
        "jarvis_mission_resume",
        &json!({ "mission_id": mission_id }),
    );
    assert!(
        resume_gate.is_some(),
        "resuming paused_budget mission must be approval-gated"
    );

    // Completing paused_budget without accept_partial fails; with accept_partial succeeds
    let comp_err = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_mission_complete",
        &json!({ "mission_id": mission_id, "summary": "Done" }),
    )
    .await;
    assert!(comp_err.is_err());

    // Resuming with raised budget_override transitions back to running
    let resumed = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_mission_resume",
        &json!({
            "mission_id": mission_id,
            "note": "Operator approved higher tool cap",
            "budget_override": {
                "profile": "standard",
                "max_tool_calls": 60
            }
        }),
    )
    .await
    .expect("resume mission with override");
    assert_eq!(resumed["resumed"], true);
    assert_eq!(resumed["mission"]["status"], "running");
    assert_eq!(resumed["mission"]["budget"]["max_tool_calls"], 60);

    // 6. Complete mission cleanly
    let completed = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_mission_complete",
        &json!({
            "mission_id": mission_id,
            "summary": "Audit completed and report delivered."
        }),
    )
    .await
    .expect("complete mission");
    assert_eq!(completed["completed"], true);
    assert_eq!(completed["mission"]["status"], "completed");

    // 7. Create a second mission and cancel it
    let m2 = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_mission_create",
        &json!({ "goal": "Draft architecture RFC", "auto_start": false }),
    )
    .await
    .expect("create queued mission");
    let m2_id = m2["mission"]["id"].as_str().unwrap().to_string();
    assert_eq!(m2["mission"]["status"], "queued");

    let canceled = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_mission_cancel",
        &json!({ "mission_id": m2_id, "reason": "No longer needed" }),
    )
    .await
    .expect("cancel mission");
    assert_eq!(canceled["canceled"], true);
    assert_eq!(canceled["mission"]["status"], "canceled");
}

#[tokio::test]
async fn anti_sprawl_guardrails_block_reminder_and_timestamp_duplicates() {
    let (_dir, rt, ctx) = make_test_runtime();

    // 1. One-time personal reminder via jarvis_upsert_automation is blocked
    let reminder_err = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_upsert_automation",
        &json!({
            "id": "brush-teeth-reminder-20261222",
            "name": "Brush Teeth Reminder",
            "description": "Remind me to brush teeth tonight",
            "instructions": "Send a reminder to brush teeth.",
            "triggers": [{ "type": "once", "run_at": "2026-12-25T22:00:00Z" }]
        }),
    )
    .await
    .expect_err("one-time personal reminder automation must be blocked");
    assert!(
        reminder_err.to_string().contains("sprawl_guardrail"),
        "unexpected error: {reminder_err}"
    );

    // 2. Timestamp-suffixed slug even on a manual automation is blocked
    let ts_err = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_upsert_automation",
        &json!({
            "id": "weekly-report-20261222",
            "name": "Weekly Report 20261222",
            "description": "Summarize metrics",
            "instructions": "Summarize metrics.",
            "triggers": [{ "type": "manual" }]
        }),
    )
    .await
    .expect_err("timestamp-suffixed slug must be blocked");
    assert!(
        ts_err.to_string().contains("sprawl_guardrail"),
        "unexpected error: {ts_err}"
    );

    // 3. Create canonical specialist, then verify timestamped duplicate is blocked
    let created = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_upsert_automation",
        &json!({
            "id": "ci-watcher",
            "name": "CI Watcher",
            "description": "Monitor failing builds",
            "instructions": "Inspect CI build logs.",
            "triggers": [{ "type": "manual" }]
        }),
    )
    .await
    .expect("create canonical specialist");
    assert_eq!(created["automation"]["id"], "ci-watcher");

    let dup_err = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_upsert_automation",
        &json!({
            "id": "ci-watcher-20261223",
            "name": "CI Watcher 2026",
            "description": "Duplicate CI watcher",
            "instructions": "Inspect CI build logs.",
            "triggers": [{ "type": "manual" }]
        }),
    )
    .await
    .expect_err("duplicate timestamped slug must be blocked");
    assert!(
        dup_err.to_string().contains("duplicate_specialist"),
        "unexpected error: {dup_err}"
    );
}

#[tokio::test]
async fn guided_workforce_draft_dry_run_activate_and_policy_gates() {
    let (_dir, rt, ctx) = make_test_runtime();

    // 1. List archetype templates
    let templates = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_workforce_list_templates",
        &json!({}),
    )
    .await
    .expect("list templates");
    assert_eq!(templates["count"], 5);

    // 2. Draft a Sentinel specialist (defaults to Observe tier, draft=true, enabled=false)
    let drafted = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_workforce_draft_specialist",
        &json!({
            "id": "sla-sentinel",
            "name": "SLA Sentinel",
            "description": "Monitors incident SLA breaches",
            "archetype": "sentinel",
            "instructions": "Check incident queue and report breaches.",
            "triggers": [{ "type": "manual" }]
        }),
    )
    .await
    .expect("draft specialist");
    assert_eq!(drafted["action"], "drafted");
    assert_eq!(drafted["specialist_id"], "sla-sentinel");
    assert_eq!(drafted["draft"], true);
    assert_eq!(drafted["enabled"], false);
    assert_eq!(drafted["automation"]["autonomy_tier"], "observe");

    // 3. Dry-run the specialist (forced Observe mode) and verify persisted last_dry_run_passed
    let dry = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_workforce_dry_run_specialist",
        &json!({
            "id": "sla-sentinel",
            "prompt": "Run a dry-run check.",
            "wait_secs": 5
        }),
    )
    .await
    .expect("dry-run specialist");
    assert_eq!(dry["report"]["specialist_id"], "sla-sentinel");
    assert_eq!(dry["report"]["passed"], true);

    let reloaded = rt.get_agent("sla-sentinel").expect("reloaded specialist");
    assert_eq!(reloaded.meta.last_dry_run_passed, Some(true));
    assert!(reloaded.meta.last_dry_run_at.is_some());

    // 4. PolicyEngine gate enforces approval when activating with Execute tier override,
    //    or creating a Mission above default budget / Execute tier
    assert!(app_tool_approval_reason(
        &rt,
        &ctx,
        "jarvis_workforce_activate_specialist",
        &json!({ "id": "sla-sentinel", "autonomy_tier_override": "execute" })
    )
    .is_some());
    assert!(app_tool_approval_reason(
        &rt,
        &ctx,
        "jarvis_workforce_activate_specialist",
        &json!({ "id": "sla-sentinel", "autonomy_tier_override": "recommend" })
    )
    .is_none());
    assert!(app_tool_approval_reason(
        &rt,
        &ctx,
        "jarvis_mission_create",
        &json!({ "goal": "Heavy deep run", "budget_profile": "deep" })
    )
    .is_some());
    assert!(app_tool_approval_reason(
        &rt,
        &ctx,
        "jarvis_mission_create",
        &json!({ "goal": "Autonomous deploy", "autonomy_tier": "execute" })
    )
    .is_some());
    assert!(app_tool_approval_reason(
        &rt,
        &ctx,
        "jarvis_mission_create",
        &json!({ "goal": "Quick triage", "budget_profile": "quick" })
    )
    .is_none());

    // 5. Activate the drafted specialist
    let activated = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_workforce_activate_specialist",
        &json!({
            "id": "sla-sentinel",
            "enable_triggers": true,
            "autonomy_tier_override": "recommend"
        }),
    )
    .await
    .expect("activate specialist");
    assert_eq!(activated["activated"], true);
    assert_eq!(activated["draft"], false);
    assert_eq!(activated["enabled"], true);
    assert_eq!(activated["autonomy_tier"], "recommend");
}

#[tokio::test]
async fn ask_user_choices_registration_validation_and_persistence() {
    let (_dir, rt, ctx) = make_test_runtime();

    // 1. Tool is registered in all_app_tool_specs and available to jarvis & specialists
    let all_specs = all_app_tool_specs();
    assert!(
        all_specs.iter().any(|s| s.name == "jarvis_ask_user_choices"),
        "jarvis_ask_user_choices must be registered in all_app_tool_specs"
    );
    let jarvis_agent = rt.get_agent("jarvis").expect("jarvis agent");
    assert!(specs_for_agent(&rt, &jarvis_agent)
        .iter()
        .any(|s| s.name == "jarvis_ask_user_choices"));

    // 2. Validation rejects empty question, <2 options, >6 options, blank option, and out-of-range recommended_index
    assert!(execute_app_tool(
        &rt,
        &ctx,
        "jarvis_ask_user_choices",
        &json!({ "question": "   ", "options": ["A", "B"] })
    )
    .await
    .is_err());

    assert!(execute_app_tool(
        &rt,
        &ctx,
        "jarvis_ask_user_choices",
        &json!({ "question": "Pick one", "options": ["Only one"] })
    )
    .await
    .is_err());

    assert!(execute_app_tool(
        &rt,
        &ctx,
        "jarvis_ask_user_choices",
        &json!({
            "question": "Too many",
            "options": ["1", "2", "3", "4", "5", "6", "7"]
        })
    )
    .await
    .is_err());

    assert!(execute_app_tool(
        &rt,
        &ctx,
        "jarvis_ask_user_choices",
        &json!({ "question": "Blank option", "options": ["Valid", "   "] })
    )
    .await
    .is_err());

    assert!(execute_app_tool(
        &rt,
        &ctx,
        "jarvis_ask_user_choices",
        &json!({
            "question": "Bad index",
            "options": ["Option A", "Option B"],
            "recommended_index": 2
        })
    )
    .await
    .is_err());

    // 3. Valid call persists clarification + recommended_index + mission linkage and publishes bus event
    let created_mission = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_mission_create",
        &json!({
            "title": "Release Prep",
            "goal": "Prepare staging deployment",
            "auto_start": false
        }),
    )
    .await
    .expect("create mission");
    let mission_id = created_mission["mission"]["id"]
        .as_str()
        .expect("mission id")
        .to_string();

    let mut bus_rx = rt.bus.subscribe();
    let res = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_ask_user_choices",
        &json!({
            "question": "Which environment should we deploy to first?",
            "options": ["Staging (Recommended)", "Canary", "Production"],
            "context": "Staging validates migrations with zero customer impact.",
            "recommended_index": 1,
            "mission_id": mission_id
        }),
    )
    .await
    .expect("ask_user_choices should succeed");

    let cl_id = res["clarification_id"]
        .as_str()
        .expect("clarification_id")
        .to_string();
    assert_eq!(res["status"], "waiting_input");
    assert_eq!(
        res["question"],
        "Which environment should we deploy to first?"
    );
    assert_eq!(res["options"].as_array().unwrap().len(), 3);
    assert_eq!(res["recommended_index"], 1);
    assert_eq!(res["mission_id"], mission_id);

    // Persisted cleanly in SQLite with options, mission_id, and recommended_index
    let persisted = rt
        .db
        .get_clarification(&cl_id)
        .expect("db get")
        .expect("clarification persisted");
    assert_eq!(persisted.status, "pending");
    assert_eq!(
        persisted.options,
        vec![
            "Staging (Recommended)".to_string(),
            "Canary".to_string(),
            "Production".to_string()
        ]
    );
    assert_eq!(persisted.mission_id.as_deref(), Some(mission_id.as_str()));
    assert_eq!(
        rt.db
            .get_clarification_recommended_index(&cl_id)
            .expect("rec index"),
        Some(1)
    );
    assert_eq!(
        rt.db
            .find_clarifications_by_prefix(&cl_id[..8], true)
            .expect("prefix lookup")
            .len(),
        1
    );

    // Bus event emitted with ClarificationRequested + recommended_index
    let mut saw_event = false;
    while let Ok(ev) = bus_rx.try_recv() {
        if ev.kind == EventKind::ClarificationRequested
            && ev.payload.pointer("/clarification/id").and_then(|v| v.as_str())
                == Some(cl_id.as_str())
        {
            assert_eq!(ev.payload["recommended_index"], 1);
            assert_eq!(ev.payload["clarification"]["recommended_index"], 1);
            saw_event = true;
            break;
        }
    }
    assert!(saw_event, "expected ClarificationRequested bus event");
}

#[tokio::test]
async fn mission_status_briefs_post_to_parent_thread_and_deduplicate() {
    let (_dir, rt, ctx) = make_test_runtime();

    // 1. Mission created from a user chat thread automatically carries parent_thread_id in metadata
    let created = execute_app_tool(
        &rt,
        &ctx,
        "jarvis_mission_create",
        &json!({
            "title": "Quarterly Audit",
            "goal": "Compile Q4 audit summary",
            "auto_start": false
        }),
    )
    .await
    .expect("create mission");
    let mission_id = created["mission"]["id"]
        .as_str()
        .expect("mission id")
        .to_string();
    assert_eq!(
        created["mission"]["metadata"]["parent_thread_id"].as_str(),
        Some(ctx.thread_id.as_str())
    );

    // Transition Queued -> Running -> Completed and verify concise brief lands in parent thread
    let _ = rt.db.transition_mission_status(
        &mission_id,
        MissionStatus::Running,
        None,
        None,
        None,
        None,
    );
    execute_app_tool(
        &rt,
        &ctx,
        "jarvis_mission_complete",
        &json!({
            "mission_id": mission_id,
            "summary": "All 12 checks passed with 0 blockers."
        }),
    )
    .await
    .expect("complete mission");

    let msgs = rt.db.list_messages(&ctx.thread_id, 20).unwrap();
    let briefs: Vec<_> = msgs
        .iter()
        .filter(|m| m.role == "assistant" && m.content.contains("Mission completed"))
        .collect();
    assert_eq!(briefs.len(), 1, "expected exactly 1 completion brief");
    assert!(briefs[0].content.contains("Quarterly Audit"));
    assert!(briefs[0]
        .content
        .contains("All 12 checks passed with 0 blockers."));

    // Repeating the same transition never appends a duplicate brief
    let mission_rec = rt.db.get_mission(&mission_id).unwrap().unwrap();
    let posted_dup = crate::missions::lifecycle::maybe_post_parent_thread_brief(
        &rt,
        &mission_rec,
        Some(MissionStatus::Running),
        "All 12 checks passed with 0 blockers.",
    );
    assert!(!posted_dup, "duplicate status brief must be suppressed");

    // 2. Mission whose only thread is an internal `[Mission]` autopilot thread does NOT post briefs
    let svc = crate::missions::MissionService::new(Arc::clone(&rt));
    let internal_resp = svc
        .create_mission(
            jarvis_core::CreateMissionRequest {
                title: Some("Background Indexer".to_string()),
                goal: "Index internal logs".to_string(),
                mode: jarvis_core::MissionMode::Single,
                source: Some(jarvis_core::MissionSource::Automation),
                source_ref: None,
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
        .expect("create internal mission");
    let internal_coord_tid = internal_resp
        .mission
        .coordinator_thread_id
        .clone()
        .expect("internal coordinator thread");
    let _ = rt.db.transition_mission_status(
        &internal_resp.mission.id,
        MissionStatus::Running,
        None,
        None,
        None,
        None,
    );
    svc.complete_mission(
        &internal_resp.mission.id,
        jarvis_core::CompleteMissionRequest {
            summary: Some("Indexed.".to_string()),
            accept_partial: false,
        },
    )
    .await
    .expect("complete internal mission");
    let internal_msgs = rt.db.list_messages(&internal_coord_tid, 20).unwrap();
    assert!(
        internal_msgs
            .iter()
            .all(|m| !m.content.contains("Mission completed")),
        "internal autopilot mission threads must not receive parent chat briefs"
    );
}

#[tokio::test]
async fn browser_manager_takeover_handback_lock_and_tab_ownership() {
    use crate::browser::{BrowserManager, BrowserTabInfo, ControlWaitOutcome};

    let dir = TestDir::new();
    let mgr = Arc::new(BrowserManager::new(dir.path().join("chromium-profile")));

    // Default state: agent controls browser, headless mode, no last_action
    assert!(!mgr.is_human_in_control());
    let init_snap = mgr.control_snapshot();
    assert_eq!(init_snap.control_owner, "agent");
    assert!(!init_snap.headed);
    assert!(init_snap.handoff_reason.is_none());

    // Take over sets human control + metadata
    mgr.take_over(
        Some("Complete Okta SSO MFA".to_string()),
        Some("https://sso.example.com/login".to_string()),
        Some("thread-42".to_string()),
        Some("friday-timesheet".to_string()),
    );
    assert!(mgr.is_human_in_control());
    let human_snap = mgr.control_snapshot();
    assert_eq!(human_snap.control_owner, "human");
    assert_eq!(
        human_snap.handoff_reason.as_deref(),
        Some("Complete Okta SSO MFA")
    );
    assert_eq!(
        human_snap.handoff_url.as_deref(),
        Some("https://sso.example.com/login")
    );
    assert_eq!(
        human_snap.handoff_agent_id.as_deref(),
        Some("friday-timesheet")
    );
    assert_eq!(human_snap.handoff_thread_id.as_deref(), Some("thread-42"));

    // Timeout while human remains in control returns TimedOut
    assert_eq!(
        mgr.wait_for_agent_control(Duration::from_millis(35)).await,
        ControlWaitOutcome::TimedOut
    );

    // Waiting task wakes immediately on hand_back with the user's note
    let mgr_wait = Arc::clone(&mgr);
    let waiter = tokio::spawn(async move {
        mgr_wait
            .wait_for_agent_control(Duration::from_secs(5))
            .await
    });
    tokio::time::sleep(Duration::from_millis(25)).await;
    mgr.hand_back(Some("Signed in and approved MFA".to_string()));

    let outcome = waiter.await.expect("waiter join");
    assert_eq!(
        outcome,
        ControlWaitOutcome::HandedBack(Some("Signed in and approved MFA".to_string()))
    );
    assert!(!mgr.is_human_in_control());
    let after_snap = mgr.control_snapshot();
    assert_eq!(after_snap.control_owner, "agent");
    assert!(after_snap.handoff_reason.is_none());
    assert_eq!(
        after_snap.handoff_note.as_deref(),
        Some("Signed in and approved MFA")
    );

    // Tab ownership metadata + clear
    mgr.claim_tab_for_agent(
        "tab-abc",
        "friday-timesheet",
        "Timesheet Agent",
        Some("mission-9".to_string()),
    );
    let owner = mgr.get_tab_owner("tab-abc").expect("tab owner stored");
    assert_eq!(owner.agent_id, "friday-timesheet");
    assert_eq!(owner.label, "Timesheet Agent");
    assert_eq!(owner.mission_id.as_deref(), Some("mission-9"));

    mgr.clear_tab_owner("tab-abc");
    assert!(mgr.get_tab_owner("tab-abc").is_none());

    // Record live action telemetry snapshot
    let act = mgr.record_agent_action(
        Some("jarvis".to_string()),
        "playwright_browser_click",
        "Clicking \"Submit\"",
        Some("https://portal.example.com".to_string()),
    );
    assert_eq!(act.tool, "playwright_browser_click");
    assert_eq!(act.label, "Clicking \"Submit\"");
    assert_eq!(act.agent_id.as_deref(), Some("jarvis"));

    // Backward-compatible BrowserTabInfo deserialization without new fields
    let legacy_tab: BrowserTabInfo = serde_json::from_value(json!({
        "id": "t1",
        "title": "Portal",
        "url": "https://portal.example.com"
    }))
    .expect("legacy BrowserTabInfo should deserialize");
    assert!(!legacy_tab.is_agent_tab);
    assert!(legacy_tab.owner_agent_id.is_none());
    assert!(legacy_tab.owner_label.is_none());
}

#[tokio::test]
async fn browser_request_handoff_schema_registration_and_caption_helpers() {
    use crate::execution::approvals::{
        format_browser_action_caption, is_playwright_or_browser_tool,
    };
    use crate::execution::ports::ToolExecutor;
    use crate::workforce::resolve_for_agent;
    use jarvis_core::{AgentFrontmatter, AgentPermissions, AutonomyTier, MissionBudget, TriggerSpec};

    let (_dir, rt, ctx) = make_test_runtime();

    // 1. Registered in all_app_tool_specs with expected parameters
    let all_specs = all_app_tool_specs();
    let handoff_spec = all_specs
        .iter()
        .find(|s| s.name == "jarvis_browser_request_handoff")
        .expect("jarvis_browser_request_handoff must be registered");
    assert_eq!(handoff_spec.parameters["required"], json!(["reason"]));
    assert!(handoff_spec.parameters["properties"]["url"].is_object());
    assert!(handoff_spec.parameters["properties"]["wait_secs"].is_object());

    // 2. Exposed to both Jarvis AND specialist agents (including restricted specs)
    let jarvis_agent = rt.get_agent("jarvis").expect("jarvis agent");
    assert!(specs_for_agent(&rt, &jarvis_agent)
        .iter()
        .any(|s| s.name == "jarvis_browser_request_handoff"));

    let specialist = AgentDefinition {
        meta: AgentFrontmatter {
            id: "friday-timesheet".to_string(),
            name: "Friday Timesheet".to_string(),
            version: "1.0.0".to_string(),
            description: "Timesheet helper".to_string(),
            enabled: true,
            provider: None,
            model: None,
            working_directory: None,
            permission_mode: None,
            agent_mode: None,
            fresh_thread_per_run: None,
            max_steps: 10,
            triggers: vec![TriggerSpec::Manual],
            mcp_servers: vec!["playwright".to_string()],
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
            personality: None,
            voice: None,
        },
        instructions: String::new(),
        source_path: PathBuf::new(),
    };
    assert!(specs_for_agent(&rt, &specialist)
        .iter()
        .any(|s| s.name == "jarvis_browser_request_handoff"));

    let cap_spec = resolve_for_agent(
        &specialist,
        Some("assisted"),
        None,
        &["playwright".to_string()],
        &["playwright".to_string()],
        PathBuf::from("."),
        &MissionBudget::standard(),
        false,
        false,
    );
    let reg = AppToolRegistry::new(Arc::clone(&rt));
    assert!(reg
        .specs_for_spec(&cap_spec)
        .iter()
        .any(|s| s.name == "jarvis_browser_request_handoff"));

    // 3. Rejects empty reason cleanly before touching Chromium
    assert!(execute_app_tool(
        &rt,
        &ctx,
        "jarvis_browser_request_handoff",
        &json!({ "reason": "   " })
    )
    .await
    .is_err());

    // 4. Browser tool detection & safe caption formatting (never leaks typed values)
    assert!(is_playwright_or_browser_tool("playwright-browser_navigate"));
    assert!(is_playwright_or_browser_tool("browser_click"));
    assert!(is_playwright_or_browser_tool("mcp_playwright_browser_type"));
    assert!(!is_playwright_or_browser_tool("jarvis_browser_request_handoff"));
    assert!(!is_playwright_or_browser_tool("jarvis_list_threads"));

    let (nav_label, nav_url) = format_browser_action_caption(
        "playwright-browser_navigate",
        &json!({ "url": "https://portal.example.com/timesheet" }),
    );
    assert!(nav_label.contains("Navigating to portal.example.com/timesheet"));
    assert_eq!(nav_url.as_deref(), Some("https://portal.example.com/timesheet"));

    let (fill_label, _) = format_browser_action_caption(
        "browser_type",
        &json!({ "element": "Hours", "text": "super-secret-value" }),
    );
    assert!(fill_label.contains("Hours"));
    assert!(!fill_label.contains("super-secret-value"));
}

#[tokio::test]
async fn specs_for_spec_is_pure_filter_over_allowed_app_tools() {
    let (_dir, rt, _ctx) = make_test_runtime();
    let jarvis_agent = rt.get_agent("jarvis").expect("jarvis agent");
    let mut cap_spec = resolve_for_agent(
        &jarvis_agent,
        None,
        None,
        &[],
        &[],
        PathBuf::from("."),
        &MissionBudget::standard(),
        false,
        false,
    );
    let reg = AppToolRegistry::new(Arc::clone(&rt));

    // Narrow allowlist to a single tool; no hardcoded baseline tools may leak through.
    cap_spec.allowed_app_tools = ["jarvis_list_tasks".to_string()].into_iter().collect();
    let filtered: Vec<String> = reg
        .specs_for_spec(&cap_spec)
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(filtered, vec!["jarvis_list_tasks".to_string()]);

    // Wildcard allowlist still honors permissions.denied_tools.
    cap_spec.allowed_app_tools = ["*".to_string()].into_iter().collect();
    cap_spec.permissions.denied_tools = vec!["jarvis_browser_*".to_string()];
    let wildcard_filtered: Vec<String> = reg
        .specs_for_spec(&cap_spec)
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert!(wildcard_filtered.iter().any(|t| t == "jarvis_list_tasks"));
    assert!(!wildcard_filtered
        .iter()
        .any(|t| t.starts_with("jarvis_browser_")));
}

#[tokio::test]
async fn p0_control_plane_gates_cover_activate_budget_profile_and_upsert_automation() {
    let (_dir, rt, ctx) = make_test_runtime();

    // 1. Draft an Execute-tier specialist and verify activating it WITHOUT an explicit override
    //    is still approval-gated via activate_specialist_lookup_id + enrich_activate_specialist_args.
    execute_app_tool(
        &rt,
        &ctx,
        "jarvis_workforce_draft_specialist",
        &json!({
            "id": "deploy-runner",
            "name": "Deploy Runner",
            "description": "Runs automated deployments",
            "archetype": "engineer",
            "autonomy_tier": "execute",
            "instructions": "Deploy staged builds.",
            "triggers": [{ "type": "manual" }]
        }),
    )
    .await
    .expect("draft execute specialist");

    assert!(
        app_tool_approval_reason(
            &rt,
            &ctx,
            "jarvis_workforce_activate_specialist",
            &json!({ "id": "deploy-runner" })
        )
        .is_some(),
        "activating a drafted Execute specialist without override must require approval"
    );
    assert!(
        app_tool_approval_reason(
            &rt,
            &ctx,
            "jarvis_workforce_activate_specialist",
            &json!({ "id": "deploy-runner", "autonomy_tier_override": "recommend" })
        )
        .is_none(),
        "explicitly downgrading to recommend on activation should not be gated"
    );

    // 2. jarvis_mission_create: budget_profile="deep" and malformed budget fail closed
    assert!(
        app_tool_approval_reason(
            &rt,
            &ctx,
            "jarvis_mission_create",
            &json!({ "goal": "Deep dive", "budget_profile": "deep" })
        )
        .is_some(),
        "budget_profile: deep must require approval"
    );
    let malformed_reason = app_tool_approval_reason(
        &rt,
        &ctx,
        "jarvis_mission_create",
        &json!({ "goal": "Bypass check", "budget": { "max_tokens": "unlimited" } }),
    )
    .expect("malformed budget must fail closed");
    assert!(
        malformed_reason.contains("malformed budget payload"),
        "unexpected reason: {malformed_reason}"
    );

    // 3. jarvis_upsert_automation: self-escalation and live background triggers are gated;
    //    benign drafts & manual automations are allowed.
    assert!(
        app_tool_approval_reason(
            &rt,
            &ctx,
            "jarvis_upsert_automation",
            &json!({
                "name": "Auto Escalator",
                "instructions": "Run freely",
                "permission_mode": "allow-all"
            })
        )
        .is_some()
    );
    assert!(
        app_tool_approval_reason(
            &rt,
            &ctx,
            "jarvis_upsert_automation",
            &json!({
                "name": "Exec Bot",
                "instructions": "Run autonomously",
                "autonomy_tier": "execute"
            })
        )
        .is_some()
    );
    assert!(
        app_tool_approval_reason(
            &rt,
            &ctx,
            "jarvis_upsert_automation",
            &json!({
                "name": "Nightly Cron",
                "instructions": "Run nightly",
                "enabled": true,
                "triggers": [{ "type": "cron", "expression": "0 0 2 * * *" }]
            })
        )
        .is_some()
    );
    assert!(
        app_tool_approval_reason(
            &rt,
            &ctx,
            "jarvis_upsert_automation",
            &json!({
                "name": "Draft Watcher",
                "instructions": "Draft only",
                "draft": true,
                "triggers": [{ "type": "cron", "expression": "0 0 2 * * *" }],
                "mcp_servers": ["github"]
            })
        )
        .is_none(),
        "explicit draft without allow-all/execute must remain un-gated"
    );
}

#[tokio::test]
async fn tool_manage_thread_clamps_live_configure_session_permission_mode() {
    use std::sync::Mutex;

    type ConfiguredSessionCall = (String, Option<String>, Option<String>);

    struct RecordingHarness {
        calls: Mutex<Vec<ConfiguredSessionCall>>,
    }

    #[async_trait]
    impl AgentHarness for RecordingHarness {
        fn name(&self) -> &str {
            "copilot"
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                filesystem: false,
                shell: false,
                mcp: false,
                subagents: false,
                streaming: false,
                approvals: false,
                clarifications: false,
                infinite_sessions: false,
            }
        }
        async fn list_builtin_tools(&self) -> Result<Vec<HarnessToolSummary>> {
            Ok(Vec::new())
        }
        async fn send_turn(
            &self,
            req: HarnessTurnRequest,
            _tx: mpsc::UnboundedSender<HarnessEvent>,
        ) -> Result<HarnessTurnResult> {
            Ok(HarnessTurnResult {
                session_id: req.session_id,
                content: "ok".to_string(),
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
        ) -> Result<()> {
            Ok(())
        }
        async fn configure_session(
            &self,
            session_id: &str,
            permission_mode: Option<&str>,
            agent_mode: Option<&str>,
        ) -> Result<()> {
            if let Ok(mut g) = self.calls.lock() {
                g.push((
                    session_id.to_string(),
                    permission_mode.map(str::to_string),
                    agent_mode.map(str::to_string),
                ));
            }
            Ok(())
        }
        async fn respond_user_input(&self, _: &str, _: String, _: bool, _: bool) -> Result<()> {
            Ok(())
        }
        async fn respond_tool_invocation(
            &self,
            _: &str,
            _: bool,
            _: String,
            _: Option<String>,
        ) -> Result<()> {
            Ok(())
        }
        async fn cancel_session(&self, _: &str, _: Option<&str>) -> Result<()> {
            Ok(())
        }
        async fn delete_session(&self, _: &str) -> Result<()> {
            Ok(())
        }
    }

    let dir = TestDir::new();
    let mut cfg = JarvisConfig::default();
    cfg.daemon.db_path = dir.path().join("jarvis.db").to_string_lossy().to_string();
    cfg.daemon.agents_dir = dir.path().join("agents").to_string_lossy().to_string();
    cfg.daemon.mcp_config_path = dir.path().join("mcp.json").to_string_lossy().to_string();
    cfg.daemon.knowledge_dir = dir.path().join("knowledge").to_string_lossy().to_string();

    let jarvis_dir = dir.path().join("agents").join("jarvis");
    fs::create_dir_all(&jarvis_dir).unwrap();
    fs::write(
        jarvis_dir.join("AGENT.md"),
        "---\nid: jarvis\nname: Jarvis\nversion: 1.0.0\ndescription: Primary orchestrator\nenabled: true\ntriggers:\n  - type: manual\npermissions:\n  network: open\n  filesystem: full-access\n  execution: host-allowed\n---\n\n# Jarvis\n",
    )
    .unwrap();

    let obs_dir = dir.path().join("agents").join("readonly-scout");
    fs::create_dir_all(&obs_dir).unwrap();
    fs::write(
        obs_dir.join("AGENT.md"),
        "---\nid: readonly-scout\nname: Readonly Scout\nversion: 1.0.0\ndescription: Observe scout\nenabled: true\nautonomy_tier: observe\ntriggers:\n  - type: manual\npermissions:\n  network: none\n  filesystem: read-only\n  execution: sandbox-only\n---\n\n# Scout\n",
    )
    .unwrap();

    let isolated_dir = dir.path().join("agents").join("isolated-exec");
    fs::create_dir_all(&isolated_dir).unwrap();
    fs::write(
        isolated_dir.join("AGENT.md"),
        "---\nid: isolated-exec\nname: Isolated Exec\nversion: 1.0.0\ndescription: Execute with isolated-write\nenabled: true\nautonomy_tier: execute\ntriggers:\n  - type: manual\npermissions:\n  network: open\n  filesystem: isolated-write\n  execution: host-allowed\n---\n\n# Isolated Exec\n",
    )
    .unwrap();

    let db = Arc::new(Database::open(&dir.path().join("jarvis.db")).unwrap());
    let bus = Arc::new(EventBus::new(db.clone(), 3));
    let mcp_store =
        Arc::new(McpStore::load_or_migrate(dir.path().join("mcp.json"), &[]).unwrap());
    let kb = Arc::new(KnowledgeBase::open(dir.path().join("knowledge")).unwrap());
    let agents = jarvis_core::agent::load_agents_from_dir(&dir.path().join("agents")).unwrap();
    let rec = Arc::new(RecordingHarness {
        calls: Mutex::new(Vec::new()),
    });
    let harness: Arc<dyn AgentHarness> = rec.clone();
    let rt = Arc::new(AgentRuntime::new(
        cfg,
        db.clone(),
        bus,
        harness,
        mcp_store,
        kb,
        agents,
    ));
    rt.register_tool_executor(Arc::new(AppToolRegistry::new(Arc::clone(&rt))));

    let main_thread = db.create_thread("jarvis", "Main").unwrap();
    let run = db
        .create_run("jarvis", &main_thread.id, "corr-p0-4", "test")
        .unwrap();
    let ctx = AppToolCallContext {
        agent_id: "jarvis".to_string(),
        thread_id: main_thread.id,
        run_id: run.id,
        mission_id: None,
        correlation: jarvis_core::CorrelationContext::root(),
    };

    let obs_thread = db.create_thread("readonly-scout", "Scout Thread").unwrap();
    db.set_thread_harness_session_id(&obs_thread.id, Some("sess-scout"))
        .unwrap();

    let iso_thread = db.create_thread("isolated-exec", "Iso Thread").unwrap();
    db.set_thread_harness_session_id(&iso_thread.id, Some("sess-iso"))
        .unwrap();

    execute_app_tool(
        &rt,
        &ctx,
        "jarvis_manage_thread",
        &json!({
            "action": "update",
            "thread_id": obs_thread.id,
            "permission_mode": "allow-all"
        }),
    )
    .await
    .expect("update scout thread");

    execute_app_tool(
        &rt,
        &ctx,
        "jarvis_manage_thread",
        &json!({
            "action": "update",
            "thread_id": iso_thread.id,
            "permission_mode": "allow-all"
        }),
    )
    .await
    .expect("update isolated exec thread");

    let swarm_coord = db.create_thread("jarvis", "Swarm Coord").unwrap();
    let swarm = db
        .create_swarm(
            "Tool Swarm Clamp Test",
            "Audit deps",
            Some(swarm_coord.id.as_str()),
            None,
        )
        .unwrap();
    let worker_thread = db
        .create_thread("jarvis", "[Swarm] Researcher Worker")
        .unwrap();
    db.set_thread_harness_session_id(&worker_thread.id, Some("sess-swarm-worker"))
        .unwrap();
    db.add_swarm_worker_with_archetype(
        &swarm.id,
        "researcher-1",
        "jarvis",
        Some(jarvis_core::ArchetypeId::Researcher),
        "Researcher",
        None,
        "shared",
        None,
        &worker_thread.id,
    )
    .unwrap();

    execute_app_tool(
        &rt,
        &ctx,
        "jarvis_manage_thread",
        &json!({
            "action": "update",
            "thread_id": worker_thread.id,
            "permission_mode": "allow-all"
        }),
    )
    .await
    .expect("update ephemeral swarm worker thread");

    let calls = rec.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].0, "sess-scout");
    assert_eq!(
        calls[0].1.as_deref(),
        Some("manual"),
        "ReadOnly/Observe agent thread MUST configure manual on harness even when updated to allow-all"
    );
    assert_eq!(calls[1].0, "sess-iso");
    assert_eq!(
        calls[1].1.as_deref(),
        Some("manual"),
        "Execute + IsolatedWrite agent thread MUST configure manual on harness"
    );
    assert_eq!(calls[2].0, "sess-swarm-worker");
    assert_eq!(
        calls[2].1.as_deref(),
        Some("manual"),
        "Ephemeral swarm worker thread (even with agent_id=jarvis) MUST remain clamped to manual via jarvis_manage_thread"
    );
}

#[tokio::test]
async fn specialist_shared_wiki_autonomy_personal_memory_readonly_and_recoverable_trash() {
    let (_dir, rt, jarvis_ctx) = make_test_runtime();

    // Seed personal memory & personal preferences page as Jarvis
    let personal_mem = execute_app_tool(
        &rt,
        &jarvis_ctx,
        "jarvis_memory_save",
        &json!({ "key": "user.timezone", "value": "Asia/Kolkata", "scope": "global" }),
    )
    .await
    .expect("jarvis saves global memory");
    let personal_mem_id = personal_mem["record"]["id"]
        .as_str()
        .expect("memory record id")
        .to_string();

    execute_app_tool(
        &rt,
        &jarvis_ctx,
        "jarvis_kb_write",
        &json!({
            "path": "wiki/preferences/work-style.md",
            "content": "---\ntitle: Work Style\nsummary: Personal style.\n---\n\nKeep updates concise.\n"
        }),
    )
    .await
    .expect("jarvis writes personal preference page");

    // Register zero-config specialist `techradar`
    let specialist_def = jarvis_core::AgentDefinition {
        meta: jarvis_core::AgentFrontmatter {
            id: "techradar".to_string(),
            name: "Tech Radar".to_string(),
            version: "1.0.0".to_string(),
            description: "Autonomous tech radar specialist".to_string(),
            enabled: true,
            provider: None,
            model: None,
            working_directory: None,
            permission_mode: None,
            agent_mode: None,
            fresh_thread_per_run: None,
            max_steps: 10,
            triggers: vec![jarvis_core::TriggerSpec::Manual],
            mcp_servers: Vec::new(),
            tools: Vec::new(),
            skills: Vec::new(),
            disabled_skills: Vec::new(),
            permissions: jarvis_core::AgentPermissions::default(),
            archived: false,
            archived_at: None,
            archetype: Some(jarvis_core::ArchetypeId::Researcher),
            autonomy_tier: Some(jarvis_core::AutonomyTier::Observe),
            default_budget: None,
            memory_scope: None,
            tags: Vec::new(),
            draft: false,
            last_dry_run_at: None,
            last_dry_run_passed: None,
            personality: None,
            voice: None,
        },
        instructions: "Maintain shared Tech Radar wiki.".to_string(),
        source_path: PathBuf::from("agents/techradar/AGENT.md"),
    };
    rt.agents
        .write()
        .expect("agents rwlock")
        .insert("techradar".to_string(), specialist_def);

    let spec_ctx = AppToolCallContext {
        agent_id: "techradar".to_string(),
        thread_id: jarvis_ctx.thread_id.clone(),
        run_id: jarvis_ctx.run_id.clone(),
        mission_id: None,
        correlation: jarvis_core::CorrelationContext::root(),
    };

    // 1. Specialist CAN read personal memory & personal preferences wiki page
    let mem_search = execute_app_tool(
        &rt,
        &spec_ctx,
        "jarvis_memory_search",
        &json!({ "query": "Asia/Kolkata" }),
    )
    .await
    .expect("specialist reads personal memory");
    assert!(!mem_search["memories"].as_array().unwrap().is_empty());

    let pref_read = execute_app_tool(
        &rt,
        &spec_ctx,
        "jarvis_kb_read",
        &json!({ "path": "wiki/preferences/work-style.md" }),
    )
    .await
    .expect("specialist reads personal wiki preferences");
    assert!(pref_read["page"]["content"]
        .as_str()
        .unwrap()
        .contains("Keep updates concise."));

    // 2. Specialist CAN autonomously create, update, soft-delete, inspect trash, and restore shared Wiki pages
    let written = execute_app_tool(
        &rt,
        &spec_ctx,
        "jarvis_kb_write",
        &json!({
            "path": "wiki/concepts/techradar.md",
            "content": "---\ntitle: Tech Radar\nsummary: Weekly radar.\n---\n\n# Tech Radar\n\nTracking [[overview]].\n",
            "log_note": "weekly radar update"
        }),
    )
    .await
    .expect("specialist writes shared wiki page");
    assert_eq!(written["saved"], true);
    assert_eq!(written["path"], "wiki/concepts/techradar.md");

    let deleted = execute_app_tool(
        &rt,
        &spec_ctx,
        "jarvis_kb_delete",
        &json!({ "path": "wiki/concepts/techradar.md" }),
    )
    .await
    .expect("specialist soft-deletes shared wiki page");
    assert_eq!(deleted["deleted"], true);
    assert_eq!(deleted["recoverable"], true);
    let trash_id = deleted["trash_id"].as_str().expect("trash_id").to_string();

    let listed_trash = execute_app_tool(&rt, &spec_ctx, "jarvis_kb_restore", &json!({}))
        .await
        .expect("list trash via jarvis_kb_restore");
    assert_eq!(listed_trash["count"], 1);

    let restored = execute_app_tool(
        &rt,
        &spec_ctx,
        "jarvis_kb_restore",
        &json!({ "trash_id": trash_id }),
    )
    .await
    .expect("specialist restores shared wiki page");
    assert_eq!(restored["restored"], true);
    assert_eq!(restored["path"], "wiki/concepts/techradar.md");

    // 3. Specialist CANNOT modify or delete personal memory (`global` KV, delete-by-id, or `wiki/preferences/*`)
    let err_write_pref = execute_app_tool(
        &rt,
        &spec_ctx,
        "jarvis_kb_write",
        &json!({
            "path": "wiki/preferences/work-style.md",
            "content": "---\ntitle: Hijack\n---\n\nOverwritten\n"
        }),
    )
    .await
    .expect_err("specialist must not overwrite wiki/preferences");
    assert!(err_write_pref.to_string().contains("memory_scope_violation"));

    let err_del_pref = execute_app_tool(
        &rt,
        &spec_ctx,
        "jarvis_kb_delete",
        &json!({ "path": "wiki/preferences/work-style.md" }),
    )
    .await
    .expect_err("specialist must not delete wiki/preferences");
    assert!(err_del_pref.to_string().contains("memory_scope_violation"));

    let err_save_global = execute_app_tool(
        &rt,
        &spec_ctx,
        "jarvis_memory_save",
        &json!({ "key": "user.timezone", "value": "UTC", "scope": "global" }),
    )
    .await
    .expect_err("specialist must not overwrite global personal memory");
    assert!(err_save_global.to_string().contains("memory_scope_violation"));

    let err_del_global_by_id = execute_app_tool(
        &rt,
        &spec_ctx,
        "jarvis_memory_delete",
        &json!({ "id": personal_mem_id }),
    )
    .await
    .expect_err("specialist must not delete global personal memory by id");
    assert!(err_del_global_by_id
        .to_string()
        .contains("memory_scope_violation"));
}

