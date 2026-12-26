use super::budget::{
    check_preflight_budget, evaluate_budget_breach, evaluate_budget_warnings, evaluate_worker_cap,
    spawn_mission_budget_watchdog_with_tick, stop_mission_budget_watchdog,
};
use super::idempotency::{derive_inbox_idempotency_key, hash_mission_create_request};
use super::swarm as mission_swarm;
use super::MissionService;
use crate::bus::EventBus;
use crate::db::missions::DeliverableListFilter;
use crate::db::{Database, UsageRecordInput};
use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
use crate::mcp_store::McpStore;
use crate::state::{ActiveRunCancel, AgentRuntime, BudgetSignal, CancelReason};
use crate::wiki::KnowledgeBase;
use anyhow::Result;
use async_trait::async_trait;
use chrono::Utc;
use jarvis_core::{
    AddSwarmWorkerRequest, ArchetypeId, AutonomyTier, BudgetDimension, CancelMissionRequest,
    CompleteMissionRequest, CreateMissionRequest, EventKind, FilesystemScope, GuardrailsConfig,
    HarnessCapabilities, HarnessToolSummary, InboxEventRequest, JarvisConfig, MissionBudget,
    MissionMode, MissionSource, MissionStatus, MissionStepStatus, MissionUsageSnapshot,
    PromoteThreadToMissionRequest, ResumeMissionRequest, RunStatus,
};
use serde_json::json;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

struct TestHarness {
    reply: String,
    delay: Duration,
    canceled_sessions: Arc<Mutex<Vec<String>>>,
}

impl TestHarness {
    fn instant(reply: &str) -> (Arc<Self>, Arc<Mutex<Vec<String>>>) {
        let canceled = Arc::new(Mutex::new(Vec::new()));
        let h = Arc::new(Self {
            reply: reply.to_string(),
            delay: Duration::from_millis(10),
            canceled_sessions: Arc::clone(&canceled),
        });
        (h, canceled)
    }

    fn slow(reply: &str, delay: Duration) -> (Arc<Self>, Arc<Mutex<Vec<String>>>) {
        let canceled = Arc::new(Mutex::new(Vec::new()));
        let h = Arc::new(Self {
            reply: reply.to_string(),
            delay,
            canceled_sessions: Arc::clone(&canceled),
        });
        (h, canceled)
    }
}

#[async_trait]
impl AgentHarness for TestHarness {
    fn name(&self) -> &str {
        "test-mission-harness"
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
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

    async fn list_builtin_tools(&self) -> Result<Vec<HarnessToolSummary>> {
        Ok(Vec::new())
    }

    async fn send_turn(
        &self,
        req: HarnessTurnRequest,
        _event_tx: mpsc::UnboundedSender<HarnessEvent>,
    ) -> Result<HarnessTurnResult> {
        tokio::time::sleep(self.delay).await;
        Ok(HarnessTurnResult {
            session_id: req.session_id,
            content: self.reply.clone(),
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

    async fn cancel_session(&self, session_id: &str, _: Option<&str>) -> Result<()> {
        if let Ok(mut g) = self.canceled_sessions.lock() {
            g.push(session_id.to_string());
        }
        Ok(())
    }

    async fn delete_session(&self, _: &str) -> Result<()> {
        Ok(())
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("jarvis-missions-{tag}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&p).expect("create temp dir");
        Self(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn make_runtime(tag: &str, harness: Arc<dyn AgentHarness>) -> (TempDir, Arc<AgentRuntime>) {
    let dir = TempDir::new(tag);
    let mut cfg = JarvisConfig::default();
    cfg.daemon.db_path = dir.0.join("jarvis.db").to_string_lossy().to_string();
    cfg.daemon.agents_dir = dir.0.join("agents").to_string_lossy().to_string();
    cfg.daemon.mcp_config_path = dir.0.join("mcp.json").to_string_lossy().to_string();
    cfg.daemon.knowledge_dir = dir.0.join("knowledge").to_string_lossy().to_string();

    let jarvis_dir = dir.0.join("agents").join("jarvis");
    fs::create_dir_all(&jarvis_dir).unwrap();
    fs::write(
        jarvis_dir.join("AGENT.md"),
        "---\nid: jarvis\nname: Jarvis\nversion: 1.0.0\ndescription: Primary orchestrator\nenabled: true\nautonomy_tier: execute\ntriggers:\n  - type: manual\n---\n\n# Jarvis\n",
    )
    .unwrap();

    let eng_dir = dir.0.join("agents").join("repo-engineer");
    fs::create_dir_all(&eng_dir).unwrap();
    fs::write(
        eng_dir.join("AGENT.md"),
        "---\nid: repo-engineer\nname: Repo Engineer\nversion: 1.0.0\ndescription: Code specialist\nenabled: true\narchetype: engineer\nautonomy_tier: execute\nmcp_servers:\n  - github\n  - fetch\ntriggers:\n  - type: manual\n---\n\n# Repo Engineer\n",
    )
    .unwrap();

    let db = Arc::new(Database::open(&dir.0.join("jarvis.db")).unwrap());
    let bus = Arc::new(EventBus::new(db.clone(), 3));
    let mcp_store = Arc::new(McpStore::load_or_migrate(dir.0.join("mcp.json"), &[]).unwrap());
    let kb = Arc::new(KnowledgeBase::open(dir.0.join("knowledge")).unwrap());
    let agents = jarvis_core::agent::load_agents_from_dir(&dir.0.join("agents")).unwrap();

    let rt = Arc::new(AgentRuntime::new(cfg, db, bus, harness, mcp_store, kb, agents));
    (dir, rt)
}

#[tokio::test]
async fn single_mode_mission_completes_and_captures_deliverable() {
    let (harness, _canceled) = TestHarness::instant(
        "# Security Audit Complete\n\nAll endpoints verified cleanly with zero critical vulnerabilities found across the workspace.",
    );
    let (_dir, rt) = make_runtime("single-complete", harness);
    let svc = MissionService::new(Arc::clone(&rt));

    let resp = svc
        .create_mission(
            CreateMissionRequest {
                title: Some("Security Audit".to_string()),
                goal: "Audit all HTTP endpoints and report findings".to_string(),
                mode: MissionMode::Single,
                source: Some(MissionSource::Manual),
                source_ref: None,
                idempotency_key: None,
                owner_agent_id: Some("jarvis".to_string()),
                coordinator_thread_id: None,
                working_directory: None,
                model: None,
                autonomy_tier: Some(AutonomyTier::Recommend),
                priority: None,
                budget: Some(MissionBudget::quick()),
                workers: Vec::new(),
                task_ids: Vec::new(),
                auto_start: true,
                metadata: json!({}),
            },
            None,
        )
        .await
        .expect("create single mission");
    assert!(!resp.deduplicated);

    // Wait for async single-mode watcher to mark mission Completed
    let mut final_status = resp.mission.status;
    for _ in 0..80 {
        if let Some(m) = svc.get_mission(&resp.mission.id).unwrap() {
            final_status = m.status;
            if final_status == MissionStatus::Completed {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(final_status, MissionStatus::Completed);

    let detail = svc
        .get_mission_detail(&resp.mission.id)
        .unwrap()
        .expect("mission detail");
    assert_eq!(detail.steps.len(), 1);
    assert_eq!(detail.steps[0].status, MissionStepStatus::Completed);
    assert_eq!(detail.runs.len(), 1);
    assert_eq!(detail.runs[0].mission_id.as_deref(), Some(resp.mission.id.as_str()));
    assert_eq!(detail.deliverables.len(), 1);
    assert!(detail.deliverables[0]
        .content
        .as_deref()
        .unwrap_or("")
        .contains("Security Audit Complete"));

    // Terminal mission cannot be resumed
    let resume_err = svc
        .resume_mission(&resp.mission.id, ResumeMissionRequest::default())
        .await;
    assert!(resume_err.is_err());
}

#[tokio::test]
async fn idempotency_replay_returns_existing_and_payload_mismatch_conflicts() {
    let (harness, _) = TestHarness::instant("Done.");
    let (_dir, rt) = make_runtime("idempotency", harness);
    let svc = MissionService::new(Arc::clone(&rt));

    let req1 = CreateMissionRequest {
        title: Some("Nightly Report".to_string()),
        goal: "Compile nightly metrics".to_string(),
        mode: MissionMode::Single,
        source: Some(MissionSource::Api),
        source_ref: Some("nightly-2026-12-24".to_string()),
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
    };

    let first = svc
        .create_mission(req1.clone(), Some("idem-key-42"))
        .await
        .expect("first create");
    assert!(!first.deduplicated);

    // Exact replay -> deduplicated = true, same mission ID
    let replay = svc
        .create_mission(req1.clone(), Some("idem-key-42"))
        .await
        .expect("replay create");
    assert!(replay.deduplicated);
    assert_eq!(replay.mission.id, first.mission.id);

    // Different goal with same idempotency key -> conflict error
    let mut conflicting = req1;
    conflicting.goal = "Completely different destructive goal".to_string();
    assert_ne!(
        hash_mission_create_request(&conflicting),
        hash_mission_create_request(&CreateMissionRequest {
            goal: "Compile nightly metrics".to_string(),
            ..conflicting.clone()
        })
    );
    let conflict_err = svc
        .create_mission(conflicting, Some("idem-key-42"))
        .await
        .expect_err("payload mismatch must conflict");
    assert!(
        conflict_err
            .to_string()
            .contains("idempotency_key_conflict"),
        "unexpected error: {conflict_err}"
    );

    // Inbox derivation sanity check
    let inbox_key = derive_inbox_idempotency_key(
        "github",
        &InboxEventRequest {
            external_id: Some("pr-12".to_string()),
            event_type: Some("comment".to_string()),
            sender: Some("alice".to_string()),
            title: None,
            message: "Please review".to_string(),
            topic: None,
            agent_id: None,
            approval_id: None,
            approval_decision: None,
            clarification_id: None,
            dry_run: false,
            idempotency_key: None,
            mission_id: None,
            create_mission: false,
            metadata: json!({}),
        },
        Some("gh-delivery-99"),
    );
    assert_eq!(inbox_key, "inbox:github:gh-delivery-99");
}

#[tokio::test]
async fn stage1_preflight_rejects_exhausted_budget_and_pauses_mission() {
    let (harness, _) = TestHarness::instant("Should never execute");
    let (_dir, rt) = make_runtime("preflight-budget", harness);
    let svc = MissionService::new(Arc::clone(&rt));

    let created = svc
        .create_mission(
            CreateMissionRequest {
                title: Some("Tight Budget Job".to_string()),
                goal: "Analyze logs".to_string(),
                mode: MissionMode::Single,
                source: Some(MissionSource::Manual),
                source_ref: None,
                idempotency_key: None,
                owner_agent_id: Some("jarvis".to_string()),
                coordinator_thread_id: None,
                working_directory: None,
                model: None,
                autonomy_tier: None,
                priority: None,
                budget: Some(MissionBudget {
                    profile: Some("custom".to_string()),
                    max_tokens: Some(1_000),
                    max_tool_calls: Some(10),
                    max_wall_clock_secs: Some(300),
                    max_workers: Some(2),
                    max_ai_credits: None,
                    max_premium_requests: None,
                    warn_threshold_pct: 80,
                }),
                workers: Vec::new(),
                task_ids: Vec::new(),
                auto_start: false,
                metadata: json!({}),
            },
            None,
        )
        .await
        .expect("create queued mission");
    let mid = created.mission.id.clone();
    let tid = created.mission.coordinator_thread_id.clone().unwrap();

    // Seed usage already exceeding max_tokens (1,200 >= 1,000)
    let seed_run = rt
        .db
        .create_run_for_mission("jarvis", &tid, Some(&mid), None, "c1", "mission", false, 0)
        .unwrap();
    rt.db
        .insert_usage_record(&UsageRecordInput {
            thread_id: tid,
            run_id: seed_run.id,
            agent_id: "jarvis".to_string(),
            subagent_id: None,
            model: "claude-sonnet-4".to_string(),
            is_byok: false,
            interaction_type: Some("turn".to_string()),
            initiator: Some("mission".to_string()),
            input_tokens: 900,
            output_tokens: 300,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            premium_cost: None,
            nano_aiu: None,
            ai_credits_status: None,
            duration_ms: Some(100),
            api_call_id: None,
        })
        .unwrap();

    let err = check_preflight_budget(&rt, &mid)
        .await
        .expect_err("preflight must reject exhausted budget");
    assert!(err.to_string().contains("budget_exceeded"));

    let paused = svc.get_mission(&mid).unwrap().unwrap();
    assert_eq!(paused.status, MissionStatus::PausedBudget);
    let breach = paused.budget_breach.expect("breach info recorded");
    assert_eq!(breach.dimension, BudgetDimension::Tokens);
    assert_eq!(breach.limit, 1_000.0);
    assert_eq!(breach.observed, 1_200.0);

    // Resuming without budget_override fails
    assert!(svc
        .resume_mission(&mid, ResumeMissionRequest::default())
        .await
        .is_err());

    // Resuming with insufficient override (still <= 1200) fails
    assert!(svc
        .resume_mission(
            &mid,
            ResumeMissionRequest {
                instruction: None,
                budget_override: Some(MissionBudget {
                    max_tokens: Some(1_100),
                    ..paused.budget.clone()
                }),
                retry_interrupted_steps: true,
            },
        )
        .await
        .is_err());

    // Completing paused_budget without accept_partial fails
    assert!(svc
        .complete_mission(
            &mid,
            CompleteMissionRequest {
                summary: Some("Done".to_string()),
                accept_partial: false,
            },
        )
        .await
        .is_err());

    // Completing paused_budget WITH accept_partial = true succeeds!
    let completed = svc
        .complete_mission(
            &mid,
            CompleteMissionRequest {
                summary: Some("Accepting partial findings".to_string()),
                accept_partial: true,
            },
        )
        .await
        .expect("complete partial");
    assert_eq!(completed.status, MissionStatus::Completed);
}

#[tokio::test]
async fn stage2_watchdog_triggers_warning_breach_cancel_session_and_suspends_during_approval() {
    let (harness, canceled_sessions) = TestHarness::slow("Still working...", Duration::from_secs(10));
    let (_dir, rt) = make_runtime("watchdog-live", harness);
    let svc = MissionService::new(Arc::clone(&rt));

    // Create mission with max_tool_calls = 5 (warn at 80% = 4) and max_wall_clock_secs = 60
    let created = svc
        .create_mission(
            CreateMissionRequest {
                title: Some("Watchdog Test".to_string()),
                goal: "Test live budget enforcement".to_string(),
                mode: MissionMode::Single,
                source: Some(MissionSource::Manual),
                source_ref: None,
                idempotency_key: None,
                owner_agent_id: Some("jarvis".to_string()),
                coordinator_thread_id: None,
                working_directory: None,
                model: None,
                autonomy_tier: None,
                priority: None,
                budget: Some(MissionBudget {
                    profile: Some("custom".to_string()),
                    max_tokens: Some(500_000),
                    max_tool_calls: Some(5),
                    max_wall_clock_secs: Some(60),
                    max_workers: Some(2),
                    max_ai_credits: None,
                    max_premium_requests: None,
                    warn_threshold_pct: 80,
                }),
                workers: Vec::new(),
                task_ids: Vec::new(),
                auto_start: false,
                metadata: json!({}),
            },
            None,
        )
        .await
        .unwrap();
    let mid = created.mission.id.clone();
    let tid = created.mission.coordinator_thread_id.clone().unwrap();

    // Transition to Running and register an active run with a live session_id
    rt.db
        .transition_mission_status(&mid, MissionStatus::Running, None, None, None, None)
        .unwrap();
    let (cancel_tx, mut cancel_rx) = watch::channel::<Option<CancelReason>>(None);
    rt.active_cancels.write().unwrap().insert(
        "run-live-1".to_string(),
        ActiveRunCancel {
            thread_id: tid.clone(),
            mission_id: Some(mid.clone()),
            session_id: Some("sess-live-1".to_string()),
            cancel_tx,
        },
    );

    let mut bus_rx = rt.bus.subscribe();
    spawn_mission_budget_watchdog_with_tick(
        Arc::clone(&rt),
        mid.clone(),
        Duration::from_millis(40),
    );
    tokio::time::sleep(Duration::from_millis(30)).await;

    // Emit 4 tool calls -> hits 80% warning threshold (4/5), mission still Running
    for i in 1..=4 {
        assert!(rt.budget_signals.emit(
            &mid,
            BudgetSignal::ToolCallStarted {
                run_id: "run-live-1".to_string(),
                tool_name: format!("tool_{i}"),
            }
        ));
    }
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        svc.get_mission(&mid).unwrap().unwrap().status,
        MissionStatus::Running
    );

    // Emit 5th tool call -> breaches max_tool_calls (5 >= 5) -> immediate cancel_session + paused_budget!
    rt.budget_signals.emit(
        &mid,
        BudgetSignal::ToolCallStarted {
            run_id: "run-live-1".to_string(),
            tool_name: "tool_5".to_string(),
        },
    );

    let cancel_reason = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Some(reason) = cancel_rx.borrow().clone() {
                return reason;
            }
            cancel_rx.changed().await.ok();
        }
    })
    .await
    .expect("watchdog must signal CancelReason::BudgetExceeded");

    assert!(matches!(
        cancel_reason,
        CancelReason::BudgetExceeded(ref b) if b.dimension == BudgetDimension::ToolCalls
    ));

    // Confirm harness.cancel_session was invoked for `sess-live-1`
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        canceled_sessions
            .lock()
            .unwrap()
            .contains(&"sess-live-1".to_string()),
        "watchdog must call harness.cancel_session on breach"
    );

    let paused = svc.get_mission(&mid).unwrap().unwrap();
    assert_eq!(paused.status, MissionStatus::PausedBudget);

    // Verify both MissionBudgetWarning and MissionBudgetExceeded were published on the bus
    let mut saw_warning = false;
    let mut saw_exceeded = false;
    while let Ok(ev) = bus_rx.try_recv() {
        if ev.mission_id.as_deref() == Some(mid.as_str()) {
            if ev.kind == EventKind::MissionBudgetWarning {
                saw_warning = true;
            }
            if ev.kind == EventKind::MissionBudgetExceeded {
                saw_exceeded = true;
            }
        }
    }
    assert!(saw_warning, "expected MissionBudgetWarning at 80%");
    assert!(saw_exceeded, "expected MissionBudgetExceeded on breach");

    // Now test active-only wall-clock suspension during WaitingApproval!
    let created_wc = svc
        .create_mission(
            CreateMissionRequest {
                title: Some("Wall Clock Pause Test".to_string()),
                goal: "Test wall clock suspension".to_string(),
                mode: MissionMode::Single,
                source: Some(MissionSource::Manual),
                source_ref: None,
                idempotency_key: None,
                owner_agent_id: Some("jarvis".to_string()),
                coordinator_thread_id: None,
                working_directory: None,
                model: None,
                autonomy_tier: None,
                priority: None,
                budget: Some(MissionBudget {
                    profile: Some("custom".to_string()),
                    max_tokens: None,
                    max_tool_calls: None,
                    max_wall_clock_secs: Some(1), // 1 second active limit
                    max_workers: None,
                    max_ai_credits: None,
                    max_premium_requests: None,
                    warn_threshold_pct: 80,
                }),
                workers: Vec::new(),
                task_ids: Vec::new(),
                auto_start: false,
                metadata: json!({}),
            },
            None,
        )
        .await
        .unwrap();
    let wc_id = created_wc.mission.id.clone();
    let wc_tid = created_wc.mission.coordinator_thread_id.clone().unwrap();
    rt.db
        .transition_mission_status(&wc_id, MissionStatus::Running, None, None, None, None)
        .unwrap();
    let wc_run = rt
        .db
        .create_run_for_mission("jarvis", &wc_tid, Some(&wc_id), None, "c-wc", "mission", false, 0)
        .unwrap();
    rt.db
        .update_run(&wc_run.id, RunStatus::WaitingApproval, 0, None)
        .unwrap();

    spawn_mission_budget_watchdog_with_tick(
        Arc::clone(&rt),
        wc_id.clone(),
        Duration::from_millis(50),
    );
    tokio::time::sleep(Duration::from_millis(30)).await;

    // Immediately pause for human approval -> wall-clock MUST suspend!
    rt.budget_signals.emit(
        &wc_id,
        BudgetSignal::RunPausedForHuman {
            run_id: wc_run.id.clone(),
        },
    );
    // Sleep 1.3s (> 1s max_wall_clock_secs) while parked on human approval -> MUST NOT breach!
    tokio::time::sleep(Duration::from_millis(1300)).await;
    let still_waiting = svc.get_mission(&wc_id).unwrap().unwrap();
    assert_ne!(
        still_waiting.status,
        MissionStatus::PausedBudget,
        "wall clock must NOT breach while suspended for human approval"
    );

    // Resume from human approval -> active wall-clock resumes and breaches after ~1.1s!
    rt.db
        .update_run(&wc_run.id, RunStatus::Running, 0, None)
        .unwrap();
    rt.budget_signals.emit(
        &wc_id,
        BudgetSignal::RunResumedFromHuman {
            run_id: wc_run.id.clone(),
        },
    );

    let mut breached_wc = false;
    for _ in 0..40 {
        if let Some(m) = svc.get_mission(&wc_id).unwrap() {
            if m.status == MissionStatus::PausedBudget {
                breached_wc = true;
                assert_eq!(
                    m.budget_breach.as_ref().map(|b| b.dimension),
                    Some(BudgetDimension::WallClockSecs)
                );
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(
        breached_wc,
        "active wall-clock should breach after resuming from human wait"
    );
    stop_mission_budget_watchdog(&rt, &wc_id);
}

#[tokio::test]
async fn boot_recovery_sweeps_orphaned_missions_runs_and_zombie_approvals() {
    let (harness, _) = TestHarness::instant("Resumed cleanly after restart.");
    let (_dir, rt) = make_runtime("boot-recovery", harness);
    let svc = MissionService::new(Arc::clone(&rt));

    let created = svc
        .create_mission(
            CreateMissionRequest {
                title: Some("In-Flight Before Crash".to_string()),
                goal: "Analyze quarterly report".to_string(),
                mode: MissionMode::Single,
                source: Some(MissionSource::Automation),
                source_ref: None,
                idempotency_key: None,
                owner_agent_id: Some("jarvis".to_string()),
                coordinator_thread_id: None,
                working_directory: None,
                model: None,
                autonomy_tier: None,
                priority: None,
                budget: Some(MissionBudget::standard()),
                workers: Vec::new(),
                task_ids: Vec::new(),
                auto_start: false,
                metadata: json!({}),
            },
            None,
        )
        .await
        .unwrap();
    let mid = created.mission.id.clone();
    let tid = created.mission.coordinator_thread_id.clone().unwrap();

    // Simulate active mission + running run + zombie pending approval at daemon crash time
    rt.db
        .transition_mission_status(&mid, MissionStatus::Running, None, None, None, None)
        .unwrap();
    let orphan_run = rt
        .db
        .create_run_for_mission("jarvis", &tid, Some(&mid), None, "c-crash", "mission", false, 0)
        .unwrap();
    let zombie_approval = rt
        .db
        .create_approval_with_id(
            "appr-zombie-1",
            &orphan_run.id,
            &tid,
            "jarvis",
            "shell",
            json!({}),
            "Need approval",
        )
        .unwrap();
    rt.db
        .update_run(&orphan_run.id, RunStatus::WaitingApproval, 1, None)
        .unwrap();

    let mut bus_rx = rt.bus.subscribe();
    let report = svc.recover_interrupted_on_boot().expect("boot recovery");
    assert_eq!(report.recovered_missions.len(), 1);
    assert_eq!(report.recovered_runs, 1);
    assert_eq!(report.expired_approvals, 1);

    let recovered = svc.get_mission(&mid).unwrap().unwrap();
    assert_eq!(recovered.status, MissionStatus::Interrupted);
    assert_eq!(
        rt.db.get_run(&orphan_run.id).unwrap().unwrap().status,
        RunStatus::Interrupted
    );
    assert_eq!(
        rt.db
            .get_approval(&zombie_approval.id)
            .unwrap()
            .unwrap()
            .status,
        jarvis_core::ApprovalStatus::Expired
    );

    // Verify EventKind::MissionRecovered was published
    let mut saw_recovered = false;
    while let Ok(ev) = bus_rx.try_recv() {
        if ev.kind == EventKind::MissionRecovered && ev.mission_id.as_deref() == Some(mid.as_str()) {
            saw_recovered = true;
        }
    }
    assert!(saw_recovered, "expected EventKind::MissionRecovered");

    // Explicit resume of interrupted mission succeeds and finishes cleanly
    let resumed = svc
        .resume_mission(
            &mid,
            ResumeMissionRequest {
                instruction: Some("Continue from last checkpoint".to_string()),
                budget_override: None,
                retry_interrupted_steps: true,
            },
        )
        .await
        .expect("resume interrupted mission");
    assert!(matches!(
        resumed.status,
        MissionStatus::Running | MissionStatus::Completed
    ));
}

#[tokio::test]
async fn promote_thread_and_swarm_worker_capability_narrowing() {
    let (harness, _) = TestHarness::instant("[done] Worker finished cleanly.");
    let (_dir, rt) = make_runtime("promote-and-swarm", harness);
    let svc = MissionService::new(Arc::clone(&rt));

    // 1. Promote an existing chat thread to a Swarm mission (auto_start = false to test deterministic spec)
    let chat_thread = rt.db.create_thread("jarvis", "Refactor Auth").unwrap();
    rt.db
        .append_message(
            &chat_thread.id,
            "user",
            "Let's refactor the auth middleware",
            None,
            None,
        )
        .unwrap();

    let promoted = svc
        .promote_thread(
            &chat_thread.id,
            PromoteThreadToMissionRequest {
                title: Some("Auth Refactor Mission".to_string()),
                goal: None,
                mode: MissionMode::Swarm,
                owner_agent_id: Some("jarvis".to_string()),
                budget: Some(MissionBudget {
                    max_workers: Some(2),
                    ..MissionBudget::standard()
                }),
                workers: Vec::new(),
                auto_start: false,
            },
        )
        .await
        .expect("promote thread");
    assert!(!promoted.deduplicated);
    assert_eq!(promoted.mission.goal, "Let's refactor the auth middleware");
    assert!(promoted.mission.swarm_id.is_some());
    assert_eq!(
        rt.db
            .get_thread(&chat_thread.id)
            .unwrap()
            .unwrap()
            .mission_id
            .as_deref(),
        Some(promoted.mission.id.as_str())
    );

    // 2. Verify swarm worker EffectiveCapabilitySpec never falls back to `jarvis`
    let swarm_id = promoted.mission.swarm_id.clone().unwrap();
    let swarm_rec = rt.db.get_swarm(&swarm_id).unwrap().unwrap();
    let (arch, spec) = mission_swarm::resolve_worker_capability_spec(
        &rt,
        &swarm_rec,
        "scout",
        Some("jarvis"), // explicitly requesting jarvis MUST NOT grant jarvis Execute tier!
        Some(ArchetypeId::Researcher),
        ".",
        false,
    );
    assert_eq!(arch, Some(ArchetypeId::Researcher));
    assert_eq!(spec.autonomy_tier, AutonomyTier::Observe);
    assert_eq!(spec.permissions.filesystem, FilesystemScope::ReadOnly);
    assert!(!spec.allowed_app_tools.contains("*"));

    // 3. Add a worker and verify archetype + mission_step creation
    let worker = mission_swarm::add_worker(
        &rt,
        &swarm_id,
        AddSwarmWorkerRequest {
            roster_name: "scout".to_string(),
            agent_id: Some("jarvis".to_string()),
            archetype: Some(ArchetypeId::Researcher),
            role: Some("Code Scout".to_string()),
            model: None,
            workspace_mode: Some("inherit".to_string()),
            brief: None,
        },
    )
    .await
    .expect("add worker");
    assert_eq!(worker.archetype, Some(ArchetypeId::Researcher));

    let steps = rt.db.list_mission_steps(&promoted.mission.id).unwrap();
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].archetype, Some(ArchetypeId::Researcher));
    assert_eq!(steps[0].swarm_worker_id.as_deref(), Some(worker.id.as_str()));

    // 4. Verify per-mission worker cap helper & cancel_mission
    let guardrails = GuardrailsConfig {
        max_concurrent_workers_per_mission: 4,
        ..Default::default()
    };
    let (cap, at_cap) = evaluate_worker_cap(&promoted.mission.budget, &guardrails, 2);
    assert_eq!(cap, 2);
    assert!(at_cap);

    let canceled = svc
        .cancel_mission(
            &promoted.mission.id,
            CancelMissionRequest {
                reason: Some("No longer needed".to_string()),
            },
        )
        .await
        .expect("cancel mission");
    assert_eq!(canceled.status, MissionStatus::Canceled);
    assert!(svc
        .list_deliverables(&DeliverableListFilter {
            mission_id: Some(promoted.mission.id.clone()),
            ..Default::default()
        })
        .unwrap()
        .is_empty());

    // Pure budget evaluator unit sanity checks (including BYOK None credits)
    let byok_usage = MissionUsageSnapshot {
        total_tokens: 800,
        tool_calls: 4,
        elapsed_active_ms: 1000,
        ai_credits: None,
        premium_requests: None,
        ..Default::default()
    };
    let byok_budget = MissionBudget {
        max_tokens: Some(1_000),
        max_tool_calls: Some(5),
        max_ai_credits: Some(1.0),
        max_premium_requests: Some(1.0),
        warn_threshold_pct: 80,
        ..MissionBudget::quick()
    };
    assert!(evaluate_budget_breach(&byok_budget, &byok_usage, None, Utc::now()).is_none());
    let warns = evaluate_budget_warnings(&byok_budget, &byok_usage);
    assert_eq!(warns.len(), 2);
}

#[tokio::test]
async fn spawn_swarm_watchdog_exits_cleanly_on_shutdown_signal() {
    let (harness, _canceled) = TestHarness::instant("ok");
    let (_dir, rt) = make_runtime("watchdog-shutdown", harness);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    mission_swarm::spawn_swarm_watchdog(Arc::clone(&rt), shutdown_rx);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(shutdown_tx.receiver_count(), 1);

    let _ = shutdown_tx.send(true);
    for _ in 0..40 {
        if shutdown_tx.receiver_count() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        shutdown_tx.receiver_count(),
        0,
        "swarm watchdog task should exit cleanly once shutdown_rx becomes true"
    );
}

#[tokio::test]
async fn superseded_budget_watchdog_does_not_unregister_replacement_signal_channel() {
    let (harness, _) = TestHarness::instant("ok");
    let (_dir, rt) = make_runtime("watchdog-supersede", harness);
    let svc = MissionService::new(Arc::clone(&rt));

    let created = svc
        .create_mission(
            CreateMissionRequest {
                title: Some("Supersession Test".to_string()),
                goal: "Ensure Watchdog #2 survives Watchdog #1 exit".to_string(),
                mode: MissionMode::Single,
                source: Some(MissionSource::Manual),
                source_ref: None,
                idempotency_key: None,
                owner_agent_id: Some("jarvis".to_string()),
                coordinator_thread_id: None,
                working_directory: None,
                model: None,
                autonomy_tier: None,
                priority: None,
                budget: Some(MissionBudget {
                    profile: Some("custom".to_string()),
                    max_tokens: None,
                    max_tool_calls: Some(3),
                    max_wall_clock_secs: None,
                    max_workers: None,
                    max_ai_credits: None,
                    max_premium_requests: None,
                    warn_threshold_pct: 80,
                }),
                workers: Vec::new(),
                task_ids: Vec::new(),
                auto_start: false,
                metadata: json!({}),
            },
            None,
        )
        .await
        .unwrap();
    let mid = created.mission.id.clone();
    rt.db
        .transition_mission_status(&mid, MissionStatus::Running, None, None, None, None)
        .unwrap();

    // Spawn Watchdog #1 then immediately supersede with Watchdog #2
    spawn_mission_budget_watchdog_with_tick(Arc::clone(&rt), mid.clone(), Duration::from_millis(30));
    spawn_mission_budget_watchdog_with_tick(Arc::clone(&rt), mid.clone(), Duration::from_millis(30));

    // Yield 60ms so Watchdog #1 exits and runs its unregister_if_gen cleanup
    tokio::time::sleep(Duration::from_millis(60)).await;

    // Emit 3 tool-call signals -> Watchdog #2 MUST still be registered and enforce PausedBudget
    for i in 1..=3 {
        assert!(
            rt.budget_signals.emit(
                &mid,
                BudgetSignal::ToolCallStarted {
                    run_id: "r-sup-1".to_string(),
                    tool_name: format!("tool_{i}"),
                }
            ),
            "Watchdog #2 signal channel must remain registered after Watchdog #1 exits"
        );
    }

    let mut paused = false;
    for _ in 0..40 {
        if let Some(m) = svc.get_mission(&mid).unwrap() {
            if m.status == MissionStatus::PausedBudget {
                paused = true;
                assert_eq!(
                    m.budget_breach.as_ref().map(|b| b.dimension),
                    Some(BudgetDimension::ToolCalls)
                );
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(paused, "Watchdog #2 must enforce PausedBudget after Watchdog #1 exits");
    stop_mission_budget_watchdog(&rt, &mid);
}

#[tokio::test]
async fn mission_clarification_pauses_then_resumes_active_wall_clock_to_breach() {
    struct ClarificationPauseHarness {
        answered: Arc<tokio::sync::Notify>,
        asked_id: Arc<std::sync::Mutex<Option<String>>>,
    }

    #[async_trait]
    impl AgentHarness for ClarificationPauseHarness {
        fn name(&self) -> &str {
            "clarification-pause"
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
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
        async fn list_builtin_tools(&self) -> Result<Vec<HarnessToolSummary>> {
            Ok(Vec::new())
        }
        async fn send_turn(
            &self,
            req: HarnessTurnRequest,
            event_tx: mpsc::UnboundedSender<HarnessEvent>,
        ) -> Result<HarnessTurnResult> {
            let cid = format!("clar-{}", uuid::Uuid::new_v4());
            *self.asked_id.lock().unwrap() = Some(cid.clone());
            let _ = event_tx.send(HarnessEvent::UserInputRequest {
                clarification_id: cid,
                question: "Which target branch?".to_string(),
                choices: vec!["main".to_string(), "staging".to_string()],
                allow_freeform: true,
            });
            // Wait until human answers clarification, then stay running so wall-clock can breach
            self.answered.notified().await;
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok(HarnessTurnResult {
                session_id: req.session_id,
                content: "done".to_string(),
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
            self.answered.notify_one();
            Ok(())
        }
        async fn respond_tool_invocation(&self, _: &str, _: bool, _: String, _: Option<String>) -> Result<()> {
            Ok(())
        }
        async fn cancel_session(&self, _: &str, _: Option<&str>) -> Result<()> {
            Ok(())
        }
        async fn delete_session(&self, _: &str) -> Result<()> {
            Ok(())
        }
    }

    let answered = Arc::new(tokio::sync::Notify::new());
    let asked_id = Arc::new(std::sync::Mutex::new(None));
    let harness: Arc<dyn AgentHarness> = Arc::new(ClarificationPauseHarness {
        answered: Arc::clone(&answered),
        asked_id: Arc::clone(&asked_id),
    });
    let (_dir, rt) = make_runtime("clarification-resume-wc", harness);
    let svc = MissionService::new(Arc::clone(&rt));

    let created = svc
        .create_mission(
            CreateMissionRequest {
                title: Some("Clarification Wall Clock".to_string()),
                goal: "Ask a clarification then resume active wall-clock".to_string(),
                mode: MissionMode::Single,
                source: Some(MissionSource::Manual),
                source_ref: None,
                idempotency_key: None,
                owner_agent_id: Some("jarvis".to_string()),
                coordinator_thread_id: None,
                working_directory: None,
                model: None,
                autonomy_tier: None,
                priority: None,
                budget: Some(MissionBudget {
                    profile: Some("custom".to_string()),
                    max_tokens: None,
                    max_tool_calls: None,
                    max_wall_clock_secs: Some(1),
                    max_workers: None,
                    max_ai_credits: None,
                    max_premium_requests: None,
                    warn_threshold_pct: 80,
                }),
                workers: Vec::new(),
                task_ids: Vec::new(),
                auto_start: false,
                metadata: json!({}),
            },
            None,
        )
        .await
        .unwrap();
    let mid = created.mission.id.clone();
    let tid = created.mission.coordinator_thread_id.clone().unwrap();
    rt.db
        .transition_mission_status(&mid, MissionStatus::Running, None, None, None, None)
        .unwrap();

    spawn_mission_budget_watchdog_with_tick(Arc::clone(&rt), mid.clone(), Duration::from_millis(40));
    tokio::time::sleep(Duration::from_millis(30)).await;

    let agent = rt.get_agent("jarvis").unwrap();
    let thread = rt.db.get_thread(&tid).unwrap().unwrap();
    let _run = crate::missions::lifecycle::spawn_mission_run(
        &rt,
        agent,
        thread,
        &mid,
        None,
        "Need your input".to_string(),
        false,
        "mission".to_string(),
        jarvis_core::CorrelationContext::root(),
        false,
    )
    .unwrap();

    // Wait for mission to transition into WaitingInput
    let mut saw_waiting_input = false;
    for _ in 0..40 {
        if let Some(m) = svc.get_mission(&mid).unwrap() {
            if m.status == MissionStatus::WaitingInput {
                saw_waiting_input = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(saw_waiting_input, "mission must transition to WaitingInput on UserInputRequest");

    // Sleep 1.2s (> 1s budget) while waiting for human input -> MUST NOT breach wall-clock
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(
        svc.get_mission(&mid).unwrap().unwrap().status,
        MissionStatus::WaitingInput,
        "mission wall-clock must remain paused during WaitingInput"
    );

    // Resolve clarification -> mission transitions back to Running and wall-clock resumes to breach 1s
    let cid = asked_id.lock().unwrap().clone().expect("clarification id recorded");
    rt.resolve_clarification(&cid, Some("main".to_string()), false, false)
        .await
        .expect("resolve clarification");

    let mut saw_running_or_breached = false;
    let mut breached_wall_clock = false;
    for _ in 0..60 {
        if let Some(m) = svc.get_mission(&mid).unwrap() {
            if m.status == MissionStatus::Running {
                saw_running_or_breached = true;
            }
            if m.status == MissionStatus::PausedBudget {
                saw_running_or_breached = true;
                breached_wall_clock = m.budget_breach.as_ref().map(|b| b.dimension)
                    == Some(BudgetDimension::WallClockSecs);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_running_or_breached,
        "mission must resume from WaitingInput after resolve_clarification"
    );
    assert!(
        breached_wall_clock,
        "active wall-clock must resume advancing and breach max_wall_clock_secs=1 after resolve_clarification"
    );
    stop_mission_budget_watchdog(&rt, &mid);
}

#[tokio::test]
async fn concurrent_create_mission_same_idempotency_key_deduplicates_without_leaks() {
    let (harness, _) = TestHarness::instant("Done.");
    let (_dir, rt) = make_runtime("concurrent-idempotency-f48", harness);
    let svc = MissionService::new(Arc::clone(&rt));

    let make_req = || CreateMissionRequest {
        title: Some("Concurrent Swarm Mission".to_string()),
        goal: "Verify atomic concurrent idempotency deduplication".to_string(),
        mode: MissionMode::Swarm,
        source: Some(MissionSource::Api),
        source_ref: Some("concurrent-ref-1".to_string()),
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
    };

    let mut handles = Vec::new();
    for _ in 0..5 {
        let svc_c = svc.clone();
        let req = make_req();
        handles.push(tokio::spawn(async move {
            svc_c
                .create_mission(req, Some("idem-concurrent-key-5"))
                .await
        }));
    }

    let mut responses = Vec::with_capacity(5);
    for h in handles {
        let res = h
            .await
            .expect("join create_mission task")
            .expect("concurrent create_mission must succeed cleanly without 400");
        responses.push(res);
    }

    let created_count = responses.iter().filter(|r| !r.deduplicated).count();
    let deduped_count = responses.iter().filter(|r| r.deduplicated).count();
    assert_eq!(created_count, 1, "exactly one caller must create the mission");
    assert_eq!(deduped_count, 4, "four concurrent callers must replay as deduplicated");

    let canonical_id = &responses[0].mission.id;
    let canonical_swarm_id = &responses[0].mission.swarm_id;
    assert!(canonical_swarm_id.is_some());
    for resp in &responses {
        assert_eq!(&resp.mission.id, canonical_id);
        assert_eq!(&resp.mission.swarm_id, canonical_swarm_id);
    }

    // Zero leaked threads, swarms, or duplicate missions in SQLite
    let missions = rt
        .db
        .list_missions(&crate::db::missions::MissionListFilter {
            include_terminal: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(missions.len(), 1, "expected exactly 1 mission row");

    let threads = rt.db.list_threads().unwrap();
    assert_eq!(threads.len(), 1, "expected exactly 1 coordinator thread row (zero leaks)");

    let swarms = rt.db.list_swarms().unwrap();
    assert_eq!(swarms.len(), 1, "expected exactly 1 swarm row (zero leaks)");

    // Conflicting payload with same key still cleanly reports conflict and leaks nothing
    let mut conflicting = make_req();
    conflicting.goal = "Different conflicting goal".to_string();
    let err = svc
        .create_mission(conflicting, Some("idem-concurrent-key-5"))
        .await
        .expect_err("conflicting payload must fail");
    assert!(err.to_string().contains("idempotency_key_conflict"));
    assert_eq!(rt.db.list_threads().unwrap().len(), 1);
    assert_eq!(rt.db.list_swarms().unwrap().len(), 1);
}

#[tokio::test]
async fn complete_mission_cancels_active_single_mode_run_and_finalizes_running_step() {
    let (harness, _canceled_sessions) =
        TestHarness::slow("Still executing long turn...", Duration::from_secs(30));
    let (_dir, rt) = make_runtime("f410-complete-active", harness);
    let svc = MissionService::new(Arc::clone(&rt));

    let created = svc
        .create_mission(
            CreateMissionRequest {
                title: Some("Early Complete Single Mission".to_string()),
                goal: "Run a slow single-mode mission and complete it early".to_string(),
                mode: MissionMode::Single,
                source: Some(MissionSource::Manual),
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
                auto_start: true,
                metadata: json!({}),
            },
            None,
        )
        .await
        .unwrap();

    let mid = created.mission.id.clone();
    assert_eq!(created.mission.status, MissionStatus::Running);

    let steps_before = rt.db.list_mission_steps(&mid).unwrap();
    assert_eq!(steps_before.len(), 1);
    assert_eq!(steps_before[0].status, MissionStepStatus::Running);
    let run_id = steps_before[0]
        .run_id
        .clone()
        .expect("running step must reference an active run");

    // Verify run is active prior to complete_mission
    let run_before = rt.db.get_run(&run_id).unwrap().unwrap();
    assert_eq!(
        run_before.status,
        RunStatus::Running,
        "expected active run before complete_mission, got {:?}",
        run_before.status
    );

    let completed = svc
        .complete_mission(
            &mid,
            CompleteMissionRequest {
                summary: Some("Operator accepted mission early".to_string()),
                accept_partial: false,
            },
        )
        .await
        .expect("complete_mission on Running single mission must succeed");
    assert_eq!(completed.status, MissionStatus::Completed);

    // Active run must be canceled immediately and remain canceled after watcher settles
    let run_after = rt.db.get_run(&run_id).unwrap().unwrap();
    assert_eq!(
        run_after.status,
        RunStatus::Canceled,
        "complete_mission must cancel active single-mode run"
    );

    let steps_after = rt.db.list_mission_steps(&mid).unwrap();
    assert_eq!(steps_after.len(), 1);
    assert_eq!(
        steps_after[0].status,
        MissionStepStatus::Completed,
        "running step must be finalized to a terminal state"
    );
    assert!(steps_after[0].finished_at.is_some());

    // Give spawned run task + completion watcher time to unwind and verify neither clobbers state
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        rt.db.get_run(&run_id).unwrap().unwrap().status,
        RunStatus::Canceled
    );
    assert_eq!(
        rt.db.list_mission_steps(&mid).unwrap()[0].status,
        MissionStepStatus::Completed
    );
    assert_eq!(
        svc.get_mission(&mid).unwrap().unwrap().status,
        MissionStatus::Completed
    );
}

#[tokio::test]
async fn mission_step_tool_calls_count_and_approval_resume_preserve_steps_taken() {
    use crate::state::{ApprovalWakeup, PendingHarnessApproval, PendingHarnessClarification};
    use jarvis_core::{ActionCategory, ClarificationRecord, RiskLevel};

    struct ToolCountingHarness;

    #[async_trait]
    impl AgentHarness for ToolCountingHarness {
        fn name(&self) -> &str {
            "tool-counting-harness"
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                filesystem: true,
                shell: true,
                mcp: true,
                subagents: false,
                streaming: true,
                approvals: true,
                clarifications: true,
                infinite_sessions: true,
            }
        }
        async fn list_builtin_tools(&self) -> Result<Vec<HarnessToolSummary>> {
            Ok(Vec::new())
        }
        async fn send_turn(
            &self,
            req: HarnessTurnRequest,
            event_tx: mpsc::UnboundedSender<HarnessEvent>,
        ) -> Result<HarnessTurnResult> {
            for i in 1..=3usize {
                let _ = event_tx.send(HarnessEvent::ToolStart {
                    tool_call_id: format!("tc-{i}"),
                    tool_name: format!("read_file_{i}"),
                    arguments: json!({ "path": format!("file_{i}.rs") }),
                    subagent_id: None,
                    parent_tool_call_id: None,
                });
                let _ = event_tx.send(HarnessEvent::ToolComplete {
                    tool_call_id: format!("tc-{i}"),
                    tool_name: format!("read_file_{i}"),
                    success: true,
                    result_preview: "ok".to_string(),
                    error: None,
                    subagent_id: None,
                    parent_tool_call_id: None,
                    spawned_subagent_id: None,
                });
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
            Ok(HarnessTurnResult {
                session_id: req.session_id,
                content: "Finished inspecting all three files with zero issues found.".to_string(),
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

    let (_dir, rt) = make_runtime("f410-tool-calls-and-resume", Arc::new(ToolCountingHarness));
    let svc = MissionService::new(Arc::clone(&rt));

    // 1. Verify mission_steps.tool_calls_count reflects actual tool call counts (3, not 0)
    let created = svc
        .create_mission(
            CreateMissionRequest {
                title: Some("Tool Call Counting Mission".to_string()),
                goal: "Run 3 tool calls and verify mission_steps.tool_calls_count".to_string(),
                mode: MissionMode::Single,
                source: Some(MissionSource::Manual),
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
                auto_start: true,
                metadata: json!({}),
            },
            None,
        )
        .await
        .unwrap();

    let mid = created.mission.id.clone();
    let mut final_mission = None;
    for _ in 0..80 {
        let m = svc.get_mission(&mid).unwrap().unwrap();
        if m.status == MissionStatus::Completed {
            final_mission = Some(m);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let final_mission = final_mission.expect("mission should complete");
    assert_eq!(final_mission.status, MissionStatus::Completed);

    let steps = rt.db.list_mission_steps(&mid).unwrap();
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].status, MissionStepStatus::Completed);
    assert_eq!(
        steps[0].tool_calls_count, 3,
        "mission_steps.tool_calls_count must reflect actual tool calls executed (3)"
    );
    assert!(
        final_mission.usage.tool_calls >= 3,
        "mission usage tool_calls should be >= 3, got {}",
        final_mission.usage.tool_calls
    );

    // 2. Verify runs.steps_taken is preserved across live human-gate approval resume
    let thread = rt.db.create_thread("jarvis", "Approval Resume Steps").unwrap();
    let run = rt
        .db
        .create_run_for_mission(
            "jarvis",
            &thread.id,
            Some(&mid),
            None,
            "corr-approval-steps",
            "mission",
            false,
            0,
        )
        .unwrap();
    rt.db
        .update_run(&run.id, RunStatus::WaitingApproval, 4, None)
        .unwrap();

    let approval_id = "appr-preserve-steps-1";
    rt.db
        .create_approval_full(
            approval_id,
            &run.id,
            &thread.id,
            "jarvis",
            "shell",
            json!({ "command": "echo hi" }),
            "Needs approval",
            Some(RiskLevel::High),
            Some(ActionCategory::ShellExec),
        )
        .unwrap();
    rt.pending_harness_approvals.write().unwrap().insert(
        approval_id.to_string(),
        PendingHarnessApproval {
            run_id: run.id.clone(),
            thread_id: thread.id.clone(),
            agent_id: "jarvis".to_string(),
            wakeup: ApprovalWakeup::HarnessRpc,
        },
    );

    rt.resolve_approval(approval_id, true, "once", None)
        .await
        .expect("resolve live approval");
    let resumed_run = rt.db.get_run(&run.id).unwrap().unwrap();
    assert_eq!(resumed_run.status, RunStatus::Running);
    assert_eq!(
        resumed_run.steps_taken, 4,
        "runs.steps_taken must be preserved across live approval resume (not reset to 0)"
    );

    // 3. Verify runs.steps_taken is preserved across live clarification resume too
    rt.db
        .update_run(&run.id, RunStatus::WaitingInput, 6, None)
        .unwrap();
    let clar_id = "clar-preserve-steps-1";
    rt.db
        .create_clarification(ClarificationRecord {
            id: clar_id.to_string(),
            run_id: run.id.clone(),
            thread_id: thread.id.clone(),
            mission_id: Some(mid.clone()),
            parent_thread_id: None,
            parent_run_id: None,
            correlation_id: "corr-clar-steps".to_string(),
            agent_id: "jarvis".to_string(),
            agent_name: "Jarvis".to_string(),
            question: "Proceed?".to_string(),
            context: None,
            options: vec!["Yes".to_string(), "No".to_string()],
            remember_key: None,
            status: "pending".to_string(),
            answer: None,
            remembered: false,
            created_at: Utc::now(),
            answered_at: None,
        })
        .unwrap();
    rt.pending_harness_clarifications.write().unwrap().insert(
        clar_id.to_string(),
        PendingHarnessClarification {
            run_id: run.id.clone(),
            thread_id: thread.id.clone(),
            agent_id: "jarvis".to_string(),
        },
    );

    rt.resolve_clarification(clar_id, Some("Yes".to_string()), false, false)
        .await
        .expect("resolve live clarification");
    let resumed_after_clar = rt.db.get_run(&run.id).unwrap().unwrap();
    assert_eq!(resumed_after_clar.status, RunStatus::Running);
    assert_eq!(
        resumed_after_clar.steps_taken, 6,
        "runs.steps_taken must be preserved across live clarification resume (not reset to 0)"
    );
}


