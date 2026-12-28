use super::*;
use crate::db::CreateThreadOptions;
use crate::state::AgentRuntime;
use anyhow::Result;
use chrono::Utc;
use jarvis_core::{
    AddSwarmWorkerRequest, CreateSwarmRequest, MergeSwarmWorktreeRequest, SwarmMessageRecord,
    SwarmRecord, SwarmWorkerRecord,
};
use serde_json::json;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

#[test]
fn swarm_digest_markdown_prefers_done_posts_and_falls_back_to_recent() {
    let now = Utc::now();
    let mk_msg = |seq: i64, kind: &str, content: &str| SwarmMessageRecord {
        id: format!("m{seq}"),
        swarm_id: "sw".into(),
        seq,
        sender: "backend".into(),
        mentions: vec![],
        content: content.into(),
        kind: kind.into(),
        created_at: now,
    };
    let swarm = SwarmRecord {
        id: "sw".into(),
        title: "Digest".into(),
        goal: "Ship digest".into(),
        status: "completed".into(),
        coordinator_thread_id: None,
        mission_id: None,
        working_directory: Some("/repo".into()),
        workers: vec![SwarmWorkerRecord {
            id: "w1".into(),
            swarm_id: "sw".into(),
            roster_name: "backend".into(),
            agent_id: "jarvis".into(),
            archetype: None,
            role: "Backend".into(),
            model: Some("gpt-5".into()),
            workspace_mode: "inherit".into(),
            worktree_path: None,
            base_commit_sha: None,
            status: "done".into(),
            thread_id: "t1".into(),
            active_run_id: None,
            last_seen_seq: 0,
            last_summary: Some("Landed API\nwith tests".into()),
            created_at: now,
            updated_at: now,
        }],
        message_count: 3,
        created_at: now,
        updated_at: now,
    };
    let msgs = vec![
        mk_msg(1, "brief", "@backend build it"),
        mk_msg(2, "update", "working"),
        mk_msg(3, "done", "@coordinator [done] shipped"),
    ];
    let md = build_swarm_digest_markdown(&swarm, &msgs);
    assert!(md.contains("## Goal\n\nShip digest"));
    assert!(md.contains("- **backend** (`jarvis`, Backend, model `gpt-5`) — done: Landed API with tests"));
    assert!(md.contains("**#3 backend** (done): @coordinator [done] shipped"));
    assert!(!md.contains("build it"));

    let fallback = build_swarm_digest_markdown(&swarm, &msgs[..2]);
    assert!(fallback.contains("**#1 backend** (brief): @backend build it"));
    assert!(fallback.contains("**#2 backend** (update): working"));

    let empty = build_swarm_digest_markdown(&swarm, &[]);
    assert!(empty.contains("_No board messages were posted._"));
}

#[test]
fn parse_swarm_mentions_extracts_valid_tokens_and_ignores_emails_and_paths() {
    assert_eq!(
        parse_swarm_mentions("@backend please review with @verifier and @ALL."),
        vec!["backend", "verifier", "all"]
    );
    // Deduplicates preserving order and normalizes case
    assert_eq!(
        parse_swarm_mentions("@Coder-1 check @coder-1 and @qa_2!"),
        vec!["coder-1", "qa_2"]
    );
    // Ignores email addresses and file/path references
    assert_eq!(
        parse_swarm_mentions(
            "Contact dev@example.com about @crates/jarvisd/src/main.rs and @Cargo.toml, cc @backend"
        ),
        vec!["backend"]
    );
    assert!(parse_swarm_mentions("No mentions here, email a.b@corp.io").is_empty());
}

#[test]
fn sanitize_roster_name_normalizes_length_and_reserved_words() {
    assert_eq!(sanitize_roster_name("Backend Worker!"), "backend-worker");
    assert_eq!(sanitize_roster_name("  QA_Runner_1 "), "qa_runner_1");
    assert_eq!(sanitize_roster_name("all"), "worker-all");
    assert_eq!(sanitize_roster_name("USER"), "worker-user");
    assert_eq!(sanitize_roster_name("!!!"), "worker");
    let long = sanitize_roster_name("super-long-worker-roster-name-exceeding-limit");
    assert!(long.len() <= 24);
    assert!(long
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_'));
}

#[test]
fn coordinator_wakeup_coalescing_and_post_rules() {
    // 1 of 2 workers done -> do not wake yet (coalesce)
    assert!(!should_wake_coordinator("active", 1, 4, 2, false));

    // 2 of 2 workers done -> wake coordinator
    assert!(should_wake_coordinator("active", 0, 5, 2, false));

    // Nothing new since last coordinator wakeup -> do not re-wake
    assert!(!should_wake_coordinator("active", 0, 5, 5, false));

    // Worker error while sibling is still working -> wake immediately
    assert!(should_wake_coordinator("active", 1, 5, 2, true));

    // Non-active swarm never wakes
    assert!(!should_wake_coordinator("completed", 0, 6, 2, true));
    assert!(!should_wake_coordinator("paused", 0, 6, 2, false));

    // User mentioning @coordinator -> wake immediately (even if workers are active)
    let user_mentions = parse_swarm_mentions("@coordinator give me an update");
    assert_eq!(
        board_post_coordinator_wake_mode(
            "user",
            &user_mentions,
            "@coordinator give me an update",
            "user_steer"
        ),
        Some(true)
    );
    assert!(should_wake_coordinator("active", 2, 6, 2, true));

    // Coordinator's own post -> never wakes itself
    let coord_mentions = parse_swarm_mentions("@coordinator note to self and @all");
    assert_eq!(
        board_post_coordinator_wake_mode(
            "coordinator",
            &coord_mentions,
            "@coordinator note to self and @all",
            "update"
        ),
        None
    );

    // Worker posting [done] -> coalesced (force_immediate = false)
    let done_mentions = parse_swarm_mentions("@coordinator [done] API landed");
    assert_eq!(
        board_post_coordinator_wake_mode(
            "backend",
            &done_mentions,
            "@coordinator [done] API landed",
            "done"
        ),
        Some(false)
    );

    // Worker asking @coordinator a mid-turn question (not done) -> wake immediately
    let question_mentions =
        parse_swarm_mentions("@coordinator should we use Postgres or SQLite?");
    assert_eq!(
        board_post_coordinator_wake_mode(
            "backend",
            &question_mentions,
            "@coordinator should we use Postgres or SQLite?",
            "update"
        ),
        Some(true)
    );
}

#[tokio::test]
async fn delete_swarm_cleans_up_worker_threads_and_preserves_coordinator_thread() {
    use crate::bus::EventBus;
    use crate::db::Database;
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use crate::mcp_store::McpStore;
    use crate::wiki::KnowledgeBase;
    use async_trait::async_trait;
    use jarvis_core::{HarnessCapabilities, HarnessToolSummary, JarvisConfig};
    use std::sync::Mutex;
    use tokio::sync::mpsc;

    struct RecordingHarness {
        deleted_sessions: Arc<Mutex<Vec<String>>>,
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
            _: &str,
            _: Option<&str>,
            _: Option<&str>,
        ) -> Result<()> {
            Ok(())
        }
        async fn respond_user_input(
            &self,
            _: &str,
            _: String,
            _: bool,
            _: bool,
        ) -> Result<()> {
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
        async fn delete_session(&self, session_id: &str) -> Result<()> {
            self.deleted_sessions
                .lock()
                .unwrap()
                .push(session_id.to_string());
            Ok(())
        }
    }

    let dir = std::env::temp_dir().join(format!("jarvis-swarm-del-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    let mut cfg = JarvisConfig::default();
    cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
    cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
    cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
    cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();

    let jarvis_dir = dir.join("agents").join("jarvis");
    std::fs::create_dir_all(&jarvis_dir).unwrap();
    std::fs::write(
        jarvis_dir.join("AGENT.md"),
        "---\nid: jarvis\nname: Jarvis\nversion: 1.0.0\ndescription: Primary assistant\nenabled: true\ntriggers:\n  - type: manual\n---\n\n# Jarvis\n",
    )
    .unwrap();

    let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
    let bus = Arc::new(EventBus::new(db.clone(), 3));
    let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
    let kb = Arc::new(KnowledgeBase::open(dir.join("knowledge")).unwrap());
    let agents = jarvis_core::agent::load_agents_from_dir(&dir.join("agents")).unwrap();
    let deleted_sessions = Arc::new(Mutex::new(Vec::<String>::new()));
    let harness: Arc<dyn AgentHarness> = Arc::new(RecordingHarness {
        deleted_sessions: Arc::clone(&deleted_sessions),
    });
    let rt = Arc::new(AgentRuntime::new(
        cfg,
        db.clone(),
        bus,
        harness,
        mcp_store,
        kb,
        agents,
    ));

    let coord_thread = db.create_thread("jarvis", "Main Coordinator Chat").unwrap();
    db.set_thread_harness_session_id(&coord_thread.id, Some("sess-coordinator"))
        .unwrap();

    let detail = create_swarm(
        &rt,
        CreateSwarmRequest {
            title: Some("Cleanup Test Swarm".to_string()),
            goal: "Test deleting worker threads".to_string(),
            coordinator_thread_id: Some(coord_thread.id.clone()),
            working_directory: Some(dir.to_string_lossy().to_string()),
            workers: Vec::new(),
            auto_start_coordinator: false,
        },
    )
    .await
    .unwrap();

    let w1 = add_worker(
        &rt,
        &detail.swarm.id,
        AddSwarmWorkerRequest {
            roster_name: "backend".to_string(),
            agent_id: Some("jarvis".to_string()),
            archetype: None,
            role: Some("Backend".to_string()),
            model: None,
            workspace_mode: Some("inherit".to_string()),
            brief: None,
        },
    )
    .await
    .unwrap();
    let w2 = add_worker(
        &rt,
        &detail.swarm.id,
        AddSwarmWorkerRequest {
            roster_name: "frontend".to_string(),
            agent_id: Some("jarvis".to_string()),
            archetype: None,
            role: Some("Frontend".to_string()),
            model: None,
            workspace_mode: Some("inherit".to_string()),
            brief: None,
        },
    )
    .await
    .unwrap();

    // Also add a worker row pointing at coordinator_thread_id to verify the preservation guard.
    let _coord_worker = db
        .add_swarm_worker(
            &detail.swarm.id,
            "coord-guard",
            "jarvis",
            "Coordinator",
            None,
            "inherit",
            None,
            &coord_thread.id,
        )
        .unwrap();

    db.set_thread_harness_session_id(&w1.thread_id, Some("sess-worker-1"))
        .unwrap();
    let w1_attachments_dir = dir.join("attachments").join(&w1.thread_id);
    std::fs::create_dir_all(&w1_attachments_dir).unwrap();
    std::fs::write(w1_attachments_dir.join("note.txt"), b"temp").unwrap();

    assert!(db.get_thread(&w1.thread_id).unwrap().is_some());
    assert!(db.get_thread(&w2.thread_id).unwrap().is_some());
    assert!(db.get_thread(&coord_thread.id).unwrap().is_some());

    let deleted = delete_swarm(&rt, &detail.swarm.id).await.unwrap();
    assert!(deleted.is_some());
    assert!(db.get_swarm(&detail.swarm.id).unwrap().is_none());

    // Worker threads must be deleted along with their harness sessions & attachments
    assert!(db.get_thread(&w1.thread_id).unwrap().is_none());
    assert!(db.get_thread(&w2.thread_id).unwrap().is_none());
    assert!(!w1_attachments_dir.exists());

    // Coordinator thread and its harness session must be preserved
    assert!(db.get_thread(&coord_thread.id).unwrap().is_some());
    let recorded = deleted_sessions.lock().unwrap().clone();
    assert_eq!(recorded, vec!["sess-worker-1".to_string()]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn queued_worker_mentions_detects_peer_coordinator_and_all_but_ignores_self() {
    let now = Utc::now();
    let make_msg = |seq: i64, sender: &str, mentions: &[&str]| SwarmMessageRecord {
        id: format!("m-{seq}"),
        swarm_id: "sw-1".into(),
        seq,
        sender: sender.into(),
        mentions: mentions.iter().map(|s| s.to_string()).collect(),
        content: String::new(),
        kind: "update".into(),
        created_at: now,
    };

    // Worker's own post mentioning itself or @all must NOT re-trigger itself
    assert!(!has_queued_worker_mentions(
        &[
            make_msg(2, "backend", &["backend"]),
            make_msg(3, "BACKEND", &["all"]),
        ],
        "backend"
    ));

    // Unrelated peer mention must NOT trigger this worker
    assert!(!has_queued_worker_mentions(
        &[make_msg(2, "coordinator", &["frontend"])],
        "backend"
    ));

    // Direct mention from coordinator or peer triggers queued steer
    assert!(has_queued_worker_mentions(
        &[make_msg(2, "coordinator", &["backend"])],
        "backend"
    ));
    assert!(has_queued_worker_mentions(
        &[make_msg(2, "verifier", &["BACKEND"])],
        "backend"
    ));

    // @all broadcast from another sender triggers queued steer
    assert!(has_queued_worker_mentions(
        &[make_msg(2, "user", &["all"])],
        "backend"
    ));
}

#[tokio::test]
async fn worktree_diff_merge_and_live_model_switch_end_to_end() {
    use crate::bus::EventBus;
    use crate::db::Database;
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use crate::mcp_store::McpStore;
    use crate::wiki::KnowledgeBase;
    use async_trait::async_trait;
    use jarvis_core::{HarnessCapabilities, HarnessToolSummary, JarvisConfig};
    use tokio::sync::mpsc;

    struct NoopHarness;

    #[async_trait]
    impl AgentHarness for NoopHarness {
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
            _: &str,
            _: Option<&str>,
            _: Option<&str>,
        ) -> Result<()> {
            Ok(())
        }
        async fn respond_user_input(
            &self,
            _: &str,
            _: String,
            _: bool,
            _: bool,
        ) -> Result<()> {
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

    let dir = std::env::temp_dir().join(format!("jarvis-swarm-wt-{}", uuid::Uuid::new_v4()));
    let repo_dir = dir.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();

    let git_ok = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git_ok(&["init"]);
    git_ok(&["config", "user.name", "Test User"]);
    git_ok(&["config", "user.email", "test@example.com"]);
    std::fs::write(repo_dir.join("README.md"), "hello\n").unwrap();
    git_ok(&["add", "-A"]);
    git_ok(&["commit", "-m", "Initial commit"]);

    let mut cfg = JarvisConfig::default();
    cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
    cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
    cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
    cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();

    let jarvis_dir = dir.join("agents").join("jarvis");
    std::fs::create_dir_all(&jarvis_dir).unwrap();
    std::fs::write(
        jarvis_dir.join("AGENT.md"),
        "---\nid: jarvis\nname: Jarvis\nversion: 1.0.0\ndescription: Primary assistant\nenabled: true\ntriggers:\n  - type: manual\n---\n\n# Jarvis\n",
    )
    .unwrap();

    let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
    let bus = Arc::new(EventBus::new(db.clone(), 3));
    let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
    let kb = Arc::new(KnowledgeBase::open(dir.join("knowledge")).unwrap());
    let agents = jarvis_core::agent::load_agents_from_dir(&dir.join("agents")).unwrap();
    let harness: Arc<dyn AgentHarness> = Arc::new(NoopHarness);
    let rt = Arc::new(AgentRuntime::new(
        cfg,
        db.clone(),
        bus,
        harness,
        mcp_store,
        kb,
        agents,
    ));

    let detail = create_swarm(
        &rt,
        CreateSwarmRequest {
            title: Some("Worktree Merge Test".to_string()),
            goal: "Write a file in worktree and merge it".to_string(),
            coordinator_thread_id: None,
            working_directory: Some(repo_dir.to_string_lossy().to_string()),
            workers: Vec::new(),
            auto_start_coordinator: false,
        },
    )
    .await
    .unwrap();

    let worker = add_worker(
        &rt,
        &detail.swarm.id,
        AddSwarmWorkerRequest {
            roster_name: "coder".to_string(),
            agent_id: Some("jarvis".to_string()),
            archetype: None,
            role: Some("Coder".to_string()),
            model: Some("gpt-4.1".to_string()),
            workspace_mode: Some("worktree".to_string()),
            brief: None,
        },
    )
    .await
    .unwrap();

    assert_eq!(worker.workspace_mode, "worktree");
    let wt_path = PathBuf::from(worker.worktree_path.as_ref().expect("worktree created"));
    assert!(wt_path.is_dir());

    // Write a new file and modify README.md inside the isolated worktree
    std::fs::write(wt_path.join("feature.txt"), "shipped by @coder\n").unwrap();
    std::fs::write(wt_path.join("README.md"), "hello\nfrom worktree\n").unwrap();

    // 1. Inspect diff before merge
    let diff = get_worker_worktree_diff(&rt, &detail.swarm.id, "coder").unwrap();
    assert!(diff.has_changes);
    assert!(diff.changed_files.iter().any(|f| f == "feature.txt"));
    assert!(diff.changed_files.iter().any(|f| f == "README.md"));
    assert!(diff.diff.contains("from worktree"));

    // Main repo should not have the worktree file yet
    assert!(!repo_dir.join("feature.txt").exists());

    // 2. Merge worktree into main repo and clean up worktree
    let merged = merge_worker_worktree(
        &rt,
        &detail.swarm.id,
        "@coder",
        MergeSwarmWorktreeRequest {
            commit_message: Some("Add feature from coder worktree".to_string()),
            cleanup_worktree: true,
        },
    )
    .await
    .unwrap();
    assert!(merged.merged, "expected merge to succeed: {:?}", merged);
    assert!(merged.commit_sha.is_some());
    assert!(merged.conflicts.is_empty());

    // File must now exist in main repo and README.md must have the new line
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("feature.txt"))
            .unwrap()
            .trim(),
        "shipped by @coder"
    );
    assert!(std::fs::read_to_string(repo_dir.join("README.md"))
        .unwrap()
        .contains("from worktree"));
    assert!(!wt_path.exists(), "worktree should be cleaned up");

    // 3. Live mid-swarm worker model switch (resume = false)
    let switched = set_worker_model(
        &rt,
        &detail.swarm.id,
        "coder",
        "claude-sonnet-4.5",
        Some("quota fallback"),
        false,
    )
    .await
    .unwrap();
    assert_eq!(switched.model.as_deref(), Some("claude-sonnet-4.5"));
    let worker_thread = db.get_thread(&worker.thread_id).unwrap().unwrap();
    assert_eq!(worker_thread.model.as_deref(), Some("claude-sonnet-4.5"));
    // Switching model with resume=false must NOT wake the worker
    assert_eq!(switched.status, "waiting");

    let board = db.list_swarm_messages(&detail.swarm.id, None, 50).unwrap();
    assert!(board.iter().any(|m| m.content.contains("[merge] Merged @coder")));
    assert!(board
        .iter()
        .any(|m| m.content.contains("Switched @coder model to `claude-sonnet-4.5` (quota fallback)")));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn recoverable_worker_error_classifier_matches_transient_and_rejects_permanent() {
    // Recoverable / transient errors
    assert!(is_recoverable_worker_error(
        "HTTP 429 Too Many Requests: rate limit exceeded"
    ));
    assert!(is_recoverable_worker_error("Connection reset by peer"));
    assert!(is_recoverable_worker_error(
        "Upstream returned 503 Service Temporarily Unavailable"
    ));
    assert!(is_recoverable_worker_error("unexpected EOF while reading stream"));
    assert!(is_recoverable_worker_error("Model is currently overloaded"));
    assert!(is_recoverable_worker_error("Gateway timeout (504)"));

    // Non-recoverable errors (including approval timeouts and permanent approval rejections)
    assert!(!is_recoverable_worker_error(
        "Approval request timed out after 300s"
    ));
    assert!(!is_recoverable_worker_error(
        "Approval timed out waiting for operator"
    ));
    assert!(!is_recoverable_worker_error("Approval rejected by policy"));
    assert!(!is_recoverable_worker_error("Approval denied by user"));
    assert!(!is_recoverable_worker_error("Invalid JSON schema in tool call"));
    assert!(!is_recoverable_worker_error("Permission denied: /etc/shadow"));
    assert!(!is_recoverable_worker_error("Compilation failed: missing semicolon"));
    assert!(!is_recoverable_worker_error(""));
}

#[tokio::test]
async fn stop_swarm_retry_worker_explicit_revival_and_startup_orphan_recovery() {
    use crate::bus::EventBus;
    use crate::db::Database;
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use crate::mcp_store::McpStore;
    use crate::wiki::KnowledgeBase;
    use async_trait::async_trait;
    use jarvis_core::{HarnessCapabilities, HarnessToolSummary, JarvisConfig};
    use tokio::sync::mpsc;

    struct QuickHarness;

    #[async_trait]
    impl AgentHarness for QuickHarness {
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
                content: "[done] Resumed and completed.".to_string(),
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
            _: &str,
            _: Option<&str>,
            _: Option<&str>,
        ) -> Result<()> {
            Ok(())
        }
        async fn respond_user_input(
            &self,
            _: &str,
            _: String,
            _: bool,
            _: bool,
        ) -> Result<()> {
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

    let dir = std::env::temp_dir().join(format!("jarvis-swarm-harden-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    let mut cfg = JarvisConfig::default();
    cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
    cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
    cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
    cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();

    let jarvis_dir = dir.join("agents").join("jarvis");
    std::fs::create_dir_all(&jarvis_dir).unwrap();
    std::fs::write(
        jarvis_dir.join("AGENT.md"),
        "---\nid: jarvis\nname: Jarvis\nversion: 1.0.0\ndescription: Primary assistant\nenabled: true\ntriggers:\n  - type: manual\n---\n\n# Jarvis\n",
    )
    .unwrap();

    let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
    let bus = Arc::new(EventBus::new(db.clone(), 3));
    let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
    let kb = Arc::new(KnowledgeBase::open(dir.join("knowledge")).unwrap());
    let agents = jarvis_core::agent::load_agents_from_dir(&dir.join("agents")).unwrap();
    let harness: Arc<dyn AgentHarness> = Arc::new(QuickHarness);
    let rt = Arc::new(AgentRuntime::new(
        cfg,
        db.clone(),
        bus,
        harness,
        mcp_store,
        kb,
        agents,
    ));

    // Verify coordinator permission_mode inheritance
    let coord_thread = db
        .create_thread_with_options(
            "jarvis",
            "Coordinator Main",
            CreateThreadOptions {
                harness: None,
                working_directory: Some(dir.to_string_lossy().to_string()),
                permission_mode: Some("allow-all".to_string()),
                agent_mode: Some("autopilot".to_string()),
                enabled_mcp_servers: None,
                model: None,
            },
            None,
            &[],
        )
        .unwrap();

    let detail = create_swarm(
        &rt,
        CreateSwarmRequest {
            title: Some("Hardening Test".to_string()),
            goal: "Test stop, retry, revival, and orphan recovery".to_string(),
            coordinator_thread_id: Some(coord_thread.id.clone()),
            working_directory: Some(dir.to_string_lossy().to_string()),
            workers: Vec::new(),
            auto_start_coordinator: false,
        },
    )
    .await
    .unwrap();

    let w1 = add_worker(
        &rt,
        &detail.swarm.id,
        AddSwarmWorkerRequest {
            roster_name: "backend".to_string(),
            agent_id: Some("jarvis".to_string()),
            archetype: None,
            role: Some("Backend".to_string()),
            model: None,
            workspace_mode: Some("inherit".to_string()),
            brief: None,
        },
    )
    .await
    .unwrap();
    let w2 = add_worker(
        &rt,
        &detail.swarm.id,
        AddSwarmWorkerRequest {
            roster_name: "frontend".to_string(),
            agent_id: Some("jarvis".to_string()),
            archetype: None,
            role: Some("Frontend".to_string()),
            model: None,
            workspace_mode: Some("inherit".to_string()),
            brief: None,
        },
    )
    .await
    .unwrap();

    // Mission-backed swarm workers enforce least-privilege narrowing (default Analyst -> manual)
    assert!(detail.swarm.mission_id.is_some());
    let w1_thread = db.get_thread(&w1.thread_id).unwrap().unwrap();
    assert_eq!(w1_thread.permission_mode, "manual");

    // Simulate w1 working and w2 blocked with a pending approval
    let run1 = db
        .create_run("jarvis", &w1.thread_id, "corr-1", "swarm")
        .unwrap();
    let run2 = db
        .create_run("jarvis", &w2.thread_id, "corr-2", "swarm")
        .unwrap();
    let pending_approval = db
        .create_approval_with_id(
            "appr-test-1",
            &run2.id,
            &w2.thread_id,
            "jarvis",
            "shell",
            json!({ "cmd": "cargo test" }),
            "Run tests",
        )
        .unwrap();
    db.update_swarm_worker_state(&w1.id, Some("working"), Some(Some(&run1.id)), None, None)
        .unwrap();
    db.update_swarm_worker_state(&w2.id, Some("blocked"), Some(Some(&run2.id)), None, None)
        .unwrap();

    // 1. Atomic stop_swarm cancels workers, denies pending approvals, marks stopped, posts [stopped]
    let stopped_swarm = stop_swarm(
        &rt,
        &detail.swarm.id,
        Some("User requested abort"),
        Some("paused"),
    )
    .await
    .unwrap()
    .expect("swarm should exist");
    assert_eq!(stopped_swarm.status, "paused");
    for w in &stopped_swarm.workers {
        assert_eq!(w.status, "stopped");
        assert_eq!(w.active_run_id, None);
    }
    let approvals_after_stop = db.list_approvals(true).unwrap();
    assert!(
        approvals_after_stop.iter().all(|a| a.id != pending_approval.id),
        "pending approval on stopped worker must be denied"
    );
    let board_after_stop = db.list_swarm_messages(&detail.swarm.id, None, 50).unwrap();
    assert!(board_after_stop
        .iter()
        .any(|m| m.content.contains("[stopped]") && m.content.contains("User requested abort")));

    // 2. retry_worker resumes paused swarm back to active and wakes the worker
    let retried = retry_worker(
        &rt,
        &detail.swarm.id,
        "backend",
        Some("Pick up where you left off"),
    )
    .await
    .unwrap();
    let swarm_after_retry = db.get_swarm(&detail.swarm.id).unwrap().unwrap();
    assert_eq!(swarm_after_retry.status, "active");
    assert_ne!(retried.status, "stopped");
    assert_ne!(retried.status, "error");

    // Wait briefly for QuickHarness turn on w1 to settle
    tokio::time::sleep(Duration::from_millis(150)).await;

    // 3. @all skips stopped worker (@frontend), while explicit @frontend from user revives it
    let _ = post_board_message(&rt, &detail.swarm.id, "user", "@all status check", "user_steer")
        .await
        .unwrap();
    let w2_after_all = db.get_swarm_worker(&w2.id).unwrap().unwrap();
    assert_eq!(
        w2_after_all.status, "stopped",
        "@all must skip stopped workers"
    );

    let _ = post_board_message(
        &rt,
        &detail.swarm.id,
        "user",
        "@frontend please resume your UI task",
        "user_steer",
    )
    .await
    .unwrap();
    let w2_after_explicit = db.get_swarm_worker(&w2.id).unwrap().unwrap();
    assert_ne!(
        w2_after_explicit.status, "stopped",
        "explicit @<stopped-worker> from user must revive it"
    );

    // Wait briefly for QuickHarness turn on w2 to settle
    tokio::time::sleep(Duration::from_millis(150)).await;

    // 4. recover_orphaned_swarms_on_startup marks stale working/blocked workers as error
    db.update_swarm_worker_state(&w1.id, Some("working"), Some(Some("dead-run-1")), None, None)
        .unwrap();
    db.update_swarm_worker_state(&w2.id, Some("blocked"), Some(Some("dead-run-2")), None, None)
        .unwrap();

    recover_orphaned_swarms_on_startup(&rt);

    let w1_recovered = db.get_swarm_worker(&w1.id).unwrap().unwrap();
    let w2_recovered = db.get_swarm_worker(&w2.id).unwrap().unwrap();
    assert_eq!(w1_recovered.status, "error");
    assert_eq!(w1_recovered.active_run_id, None);
    assert!(w1_recovered
        .last_summary
        .as_deref()
        .unwrap_or("")
        .contains("Interrupted by daemon restart"));
    assert_eq!(w2_recovered.status, "error");
    assert_eq!(w2_recovered.active_run_id, None);
    assert!(w2_recovered
        .last_summary
        .as_deref()
        .unwrap_or("")
        .contains("@frontend"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn p0_12_swarm_terminal_propagation_delete_cleanup_and_standalone_mission_backing() {
    use crate::bus::EventBus;
    use crate::db::Database;
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use crate::mcp_store::McpStore;
    use crate::missions::MissionService;
    use crate::wiki::KnowledgeBase;
    use async_trait::async_trait;
    use jarvis_core::{
        CreateMissionRequest, HarnessCapabilities, HarnessToolSummary, JarvisConfig, MissionMode,
        MissionSource, MissionStatus, MissionStepKind, MissionStepStatus,
    };
    use tokio::sync::mpsc;

    struct ConfigurableHarness {
        fail_turn: bool,
    }

    #[async_trait]
    impl AgentHarness for ConfigurableHarness {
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
            if self.fail_turn {
                return Err(anyhow::anyhow!("coordinator planner crashed"));
            }
            Ok(HarnessTurnResult {
                session_id: req.session_id,
                content: "Planned slices.".to_string(),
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
            _: &str,
            _: Option<&str>,
            _: Option<&str>,
        ) -> Result<()> {
            Ok(())
        }
        async fn respond_user_input(
            &self,
            _: &str,
            _: String,
            _: bool,
            _: bool,
        ) -> Result<()> {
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

    let make_rt = |tag: &str, fail_turn: bool| {
        let dir =
            std::env::temp_dir().join(format!("jarvis-swarm-p0-12-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        let mut cfg = JarvisConfig::default();
        cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
        cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
        cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
        cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();

        let jarvis_dir = dir.join("agents").join("jarvis");
        std::fs::create_dir_all(&jarvis_dir).unwrap();
        std::fs::write(
            jarvis_dir.join("AGENT.md"),
            "---\nid: jarvis\nname: Jarvis\nversion: 1.0.0\ndescription: Primary assistant\nenabled: true\ntriggers:\n  - type: manual\n---\n\n# Jarvis\n",
        )
        .unwrap();

        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(db.clone(), 3));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("knowledge")).unwrap());
        let agents = jarvis_core::agent::load_agents_from_dir(&dir.join("agents")).unwrap();
        let harness: Arc<dyn AgentHarness> = Arc::new(ConfigurableHarness { fail_turn });
        let rt = Arc::new(AgentRuntime::new(
            cfg,
            db.clone(),
            bus,
            harness,
            mcp_store,
            kb,
            agents,
        ));
        (dir, db, rt)
    };

    // (a) + (d) Standalone create_swarm creates a linked Mission with active watchdog;
    // update_swarm_status("completed") transitions parent Mission to Completed & unregisters watchdog.
    let (dir_a, db_a, rt_a) = make_rt("complete", false);
    let standalone = create_swarm(
        &rt_a,
        CreateSwarmRequest {
            title: Some("Standalone Swarm".to_string()),
            goal: "Verify linked mission and completion propagation".to_string(),
            coordinator_thread_id: None,
            working_directory: Some(dir_a.to_string_lossy().to_string()),
            workers: Vec::new(),
            auto_start_coordinator: false,
        },
    )
    .await
    .unwrap();
    let mid_a = standalone
        .swarm
        .mission_id
        .clone()
        .expect("standalone create_swarm must create and link a Mission");
    let mission_a = db_a.get_mission(&mid_a).unwrap().expect("mission exists");
    assert_eq!(mission_a.mode, MissionMode::Swarm);
    assert_eq!(mission_a.status, MissionStatus::Running);
    assert_eq!(mission_a.swarm_id.as_deref(), Some(standalone.swarm.id.as_str()));
    assert!(
        rt_a.mission_coord
            .active_watchdogs
            .lock()
            .unwrap()
            .contains_key(&mid_a),
        "budget watchdog should be registered for active swarm mission"
    );

    let completed_swarm = update_swarm_status(&rt_a, &standalone.swarm.id, "completed")
        .await
        .unwrap()
        .expect("swarm present");
    assert_eq!(completed_swarm.status, "completed");

    let mission_a_after = db_a.get_mission(&mid_a).unwrap().expect("mission exists");
    assert_eq!(mission_a_after.status, MissionStatus::Completed);
    assert!(
        !rt_a
            .mission_coord
            .active_watchdogs
            .lock()
            .unwrap()
            .contains_key(&mid_a),
        "budget watchdog must be unregistered when swarm completes"
    );
    let _ = std::fs::remove_dir_all(&dir_a);

    // (b) update_swarm_status("failed") transitions parent Mission to Failed & unregisters watchdog.
    let (dir_b, db_b, rt_b) = make_rt("fail", false);
    let detail_b = create_swarm(
        &rt_b,
        CreateSwarmRequest {
            title: Some("Failure Propagation Swarm".to_string()),
            goal: "Verify failed swarm transitions parent mission".to_string(),
            coordinator_thread_id: None,
            working_directory: Some(dir_b.to_string_lossy().to_string()),
            workers: Vec::new(),
            auto_start_coordinator: false,
        },
    )
    .await
    .unwrap();
    let mid_b = detail_b.swarm.mission_id.clone().expect("linked mission");
    let _ = update_swarm_status(&rt_b, &detail_b.swarm.id, "failed")
        .await
        .unwrap();
    let mission_b_after = db_b.get_mission(&mid_b).unwrap().expect("mission exists");
    assert_eq!(mission_b_after.status, MissionStatus::Failed);
    assert!(
        !rt_b
            .mission_coord
            .active_watchdogs
            .lock()
            .unwrap()
            .contains_key(&mid_b)
    );
    let _ = std::fs::remove_dir_all(&dir_b);

    // (c) delete_mission cleans up its backing swarm (and worker threads),
    // and delete_swarm on an active mission cancels the parent mission first.
    let (dir_c, db_c, rt_c) = make_rt("delete", false);
    let svc_c = MissionService::new(Arc::clone(&rt_c));
    let created_c = svc_c
        .create_mission(
            CreateMissionRequest {
                title: Some("Delete Cleanup Mission".to_string()),
                goal: "Verify delete_mission deletes backing swarm".to_string(),
                mode: MissionMode::Swarm,
                source: Some(MissionSource::Manual),
                source_ref: None,
                idempotency_key: None,
                owner_agent_id: Some("jarvis".to_string()),
                coordinator_thread_id: None,
                working_directory: Some(dir_c.to_string_lossy().to_string()),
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
    let sid_c = created_c
        .mission
        .swarm_id
        .clone()
        .expect("swarm created for swarm mission");
    let worker_c = add_worker(
        &rt_c,
        &sid_c,
        AddSwarmWorkerRequest {
            roster_name: "cleanup-worker".to_string(),
            agent_id: Some("jarvis".to_string()),
            archetype: None,
            role: Some("Worker".to_string()),
            model: None,
            workspace_mode: Some("inherit".to_string()),
            brief: None,
        },
    )
    .await
    .unwrap();
    assert!(db_c.get_swarm(&sid_c).unwrap().is_some());
    assert!(db_c.get_thread(&worker_c.thread_id).unwrap().is_some());

    let deleted_ok = svc_c
        .delete_mission(&created_c.mission.id, true)
        .await
        .unwrap();
    assert!(deleted_ok);
    assert!(db_c.get_mission(&created_c.mission.id).unwrap().is_none());
    assert!(
        db_c.get_swarm(&sid_c).unwrap().is_none(),
        "delete_mission must delete its backing swarm"
    );
    assert!(
        db_c.get_thread(&worker_c.thread_id).unwrap().is_none(),
        "delete_mission must clean up backing swarm worker threads"
    );

    // Reverse direction: delete_swarm on an active mission cancels parent mission first
    let detail_del = create_swarm(
        &rt_c,
        CreateSwarmRequest {
            title: Some("Reverse Delete Swarm".to_string()),
            goal: "Verify delete_swarm cancels active parent mission".to_string(),
            coordinator_thread_id: None,
            working_directory: Some(dir_c.to_string_lossy().to_string()),
            workers: Vec::new(),
            auto_start_coordinator: false,
        },
    )
    .await
    .unwrap();
    let mid_del = detail_del.swarm.mission_id.clone().expect("linked mission");
    let _ = delete_swarm(&rt_c, &detail_del.swarm.id).await.unwrap();
    let mission_del_after = db_c.get_mission(&mid_del).unwrap().expect("mission exists");
    assert_eq!(mission_del_after.status, MissionStatus::Canceled);
    assert!(
        !rt_c
            .mission_coord
            .active_watchdogs
            .lock()
            .unwrap()
            .contains_key(&mid_del)
    );
    let _ = std::fs::remove_dir_all(&dir_c);

    // (e) Plan step completion watcher: completes Plan step on success; fails Plan step AND Mission
    // when coordinator planning fails with 0 workers spawned.
    let (dir_p1, db_p1, rt_p1) = make_rt("plan-ok", false);
    let svc_p1 = MissionService::new(Arc::clone(&rt_p1));
    let m_ok = svc_p1
        .create_mission(
            CreateMissionRequest {
                title: Some("Plan Step Success".to_string()),
                goal: "Plan swarm slices".to_string(),
                mode: MissionMode::Swarm,
                source: Some(MissionSource::Manual),
                source_ref: None,
                idempotency_key: None,
                owner_agent_id: Some("jarvis".to_string()),
                coordinator_thread_id: None,
                working_directory: Some(dir_p1.to_string_lossy().to_string()),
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
    tokio::time::sleep(Duration::from_millis(250)).await;
    let steps_ok = db_p1.list_mission_steps(&m_ok.mission.id).unwrap();
    let plan_step_ok = steps_ok
        .iter()
        .find(|s| s.step_kind == MissionStepKind::Plan)
        .expect("Plan step created");
    assert_eq!(plan_step_ok.status, MissionStepStatus::Completed);
    let _ = std::fs::remove_dir_all(&dir_p1);

    let (dir_p2, db_p2, rt_p2) = make_rt("plan-fail", true);
    let svc_p2 = MissionService::new(Arc::clone(&rt_p2));
    let m_fail = svc_p2
        .create_mission(
            CreateMissionRequest {
                title: Some("Plan Step Fail".to_string()),
                goal: "Fail during planning with zero workers".to_string(),
                mode: MissionMode::Swarm,
                source: Some(MissionSource::Manual),
                source_ref: None,
                idempotency_key: None,
                owner_agent_id: Some("jarvis".to_string()),
                coordinator_thread_id: None,
                working_directory: Some(dir_p2.to_string_lossy().to_string()),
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
    tokio::time::sleep(Duration::from_millis(250)).await;
    let steps_fail = db_p2.list_mission_steps(&m_fail.mission.id).unwrap();
    let plan_step_fail = steps_fail
        .iter()
        .find(|s| s.step_kind == MissionStepKind::Plan)
        .expect("Plan step created");
    assert_eq!(plan_step_fail.status, MissionStepStatus::Failed);
    let m_fail_after = db_p2.get_mission(&m_fail.mission.id).unwrap().unwrap();
    assert_eq!(
        m_fail_after.status,
        MissionStatus::Failed,
        "mission must fail when Plan step fails with 0 workers spawned"
    );
    let _ = std::fs::remove_dir_all(&dir_p2);
}

fn make_swarm_test_runtime(
    tag: &str,
    harness: Arc<dyn crate::harness::AgentHarness>,
) -> (PathBuf, Arc<crate::db::Database>, Arc<AgentRuntime>) {
    use crate::bus::EventBus;
    use crate::db::Database;
    use crate::mcp_store::McpStore;
    use crate::wiki::KnowledgeBase;
    use jarvis_core::JarvisConfig;

    let dir = std::env::temp_dir().join(format!("jarvis-swarm-{tag}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    let mut cfg = JarvisConfig::default();
    cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
    cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
    cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
    cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();

    let jarvis_dir = dir.join("agents").join("jarvis");
    std::fs::create_dir_all(&jarvis_dir).unwrap();
    std::fs::write(
        jarvis_dir.join("AGENT.md"),
        "---\nid: jarvis\nname: Jarvis\nversion: 1.0.0\ndescription: Primary assistant\nenabled: true\nautonomy_tier: execute\ntriggers:\n  - type: manual\n---\n\n# Jarvis\n",
    )
    .unwrap();

    let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
    let bus = Arc::new(EventBus::new(db.clone(), 3));
    let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
    let kb = Arc::new(KnowledgeBase::open(dir.join("knowledge")).unwrap());
    let agents = jarvis_core::agent::load_agents_from_dir(&dir.join("agents")).unwrap();
    let rt = Arc::new(AgentRuntime::new(
        cfg,
        db.clone(),
        bus,
        harness,
        mcp_store,
        kb,
        agents,
    ));
    (dir, db, rt)
}

#[tokio::test]
async fn f4_6_retry_worker_mid_flight_stale_watcher_never_clobbers_new_run() {
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use async_trait::async_trait;
    use jarvis_core::{HarnessCapabilities, HarnessToolSummary};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::mpsc;

    struct MidFlightRetryHarness {
        worker_calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl AgentHarness for MidFlightRetryHarness {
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
            // Only count worker turns (not coordinator wakeups)
            if req.prompt.contains("[Internal Swarm Coordinator Wakeup") {
                return Ok(HarnessTurnResult {
                    session_id: req.session_id,
                    content: "Coordinator acknowledged.".to_string(),
                    reasoning_text: None,
                    already_committed: false,
                    tool_executions: Vec::new(),
                });
            }
            let n = self.worker_calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                // Run-1 stays in-flight long enough for retry_worker to cancel it mid-flight
                tokio::time::sleep(Duration::from_secs(5)).await;
                Ok(HarnessTurnResult {
                    session_id: req.session_id,
                    content: "[done] Stale Run-1 output".to_string(),
                    reasoning_text: None,
                    already_committed: false,
                    tool_executions: Vec::new(),
                })
            } else {
                tokio::time::sleep(Duration::from_millis(30)).await;
                Ok(HarnessTurnResult {
                    session_id: req.session_id,
                    content: "[done] Run-2 succeeded cleanly".to_string(),
                    reasoning_text: None,
                    already_committed: false,
                    tool_executions: Vec::new(),
                })
            }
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

    let worker_calls = Arc::new(AtomicUsize::new(0));
    let harness: Arc<dyn AgentHarness> = Arc::new(MidFlightRetryHarness {
        worker_calls: Arc::clone(&worker_calls),
    });
    let (dir, db, rt) = make_swarm_test_runtime("f46-midflight-retry", harness);

    let detail = create_swarm(
        &rt,
        CreateSwarmRequest {
            title: Some("Mid-flight Retry Test".to_string()),
            goal: "Ensure stale watcher never clobbers retry run".to_string(),
            coordinator_thread_id: None,
            working_directory: Some(dir.to_string_lossy().to_string()),
            workers: Vec::new(),
            auto_start_coordinator: false,
        },
    )
    .await
    .unwrap();

    let worker = add_worker(
        &rt,
        &detail.swarm.id,
        AddSwarmWorkerRequest {
            roster_name: "coder".to_string(),
            agent_id: Some("jarvis".to_string()),
            archetype: None,
            role: Some("Coder".to_string()),
            model: None,
            workspace_mode: Some("inherit".to_string()),
            brief: Some("Start run-1".to_string()),
        },
    )
    .await
    .unwrap();

    // Wait until run-1 is actively executing inside the harness
    for _ in 0..80 {
        if worker_calls.load(Ordering::SeqCst) >= 1 {
            if let Some(w) = db.get_swarm_worker(&worker.id).unwrap() {
                if w.status == "working" && w.active_run_id.is_some() {
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let w_before = db.get_swarm_worker(&worker.id).unwrap().unwrap();
    let run_1_id = w_before.active_run_id.clone().expect("run-1 active");

    // Retry worker mid-flight -> cancels run-1 and launches run-2
    let retried = retry_worker(
        &rt,
        &detail.swarm.id,
        "coder",
        Some("Finish cleanly via run-2"),
    )
    .await
    .unwrap();
    assert_ne!(
        retried.active_run_id.as_deref(),
        Some(run_1_id.as_str()),
        "retry_worker must replace run-1"
    );

    // Wait for run-2 to complete and settle
    for _ in 0..100 {
        if db.get_swarm_worker(&worker.id).unwrap().unwrap().status == "done" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    // Give any stale watcher extra time to prove it does NOT clobber back to "stopped"
    tokio::time::sleep(Duration::from_millis(120)).await;
    let final_worker = db.get_swarm_worker(&worker.id).unwrap().unwrap();

    assert_eq!(
        final_worker.status, "done",
        "stale canceled run-1 watcher must NEVER clobber run-2 to stopped"
    );
    assert!(
        final_worker
            .last_summary
            .as_deref()
            .unwrap_or("")
            .contains("Run-2 succeeded cleanly"),
        "expected run-2 summary, got {:?}",
        final_worker.last_summary
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn f4_6_paused_budget_swarm_rejects_retry_and_blocks_coordinator_wakeup() {
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use async_trait::async_trait;
    use jarvis_core::{
        BudgetBreachInfo, BudgetDimension, HarnessCapabilities, HarnessToolSummary, MissionStatus,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::mpsc;

    struct CountingHarness {
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl AgentHarness for CountingHarness {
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
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(HarnessTurnResult {
                session_id: req.session_id,
                content: "[done] ok".to_string(),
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

    let calls = Arc::new(AtomicUsize::new(0));
    let harness: Arc<dyn AgentHarness> = Arc::new(CountingHarness {
        calls: Arc::clone(&calls),
    });
    let (dir, db, rt) = make_swarm_test_runtime("f46-paused-budget", harness);

    let detail = create_swarm(
        &rt,
        CreateSwarmRequest {
            title: Some("Budget Paused Swarm".to_string()),
            goal: "Test paused_budget guard".to_string(),
            coordinator_thread_id: None,
            working_directory: Some(dir.to_string_lossy().to_string()),
            workers: Vec::new(),
            auto_start_coordinator: false,
        },
    )
    .await
    .unwrap();
    let mid = detail.swarm.mission_id.clone().expect("linked mission");
    let _worker = add_worker(
        &rt,
        &detail.swarm.id,
        AddSwarmWorkerRequest {
            roster_name: "analyst".to_string(),
            agent_id: Some("jarvis".to_string()),
            archetype: None,
            role: Some("Analyst".to_string()),
            model: None,
            workspace_mode: Some("inherit".to_string()),
            brief: None,
        },
    )
    .await
    .unwrap();

    // Pause the parent mission for budget breach
    let breach = BudgetBreachInfo {
        dimension: BudgetDimension::WallClockSecs,
        observed: 120.0,
        limit: 60.0,
        run_id: None,
        triggered_at: Utc::now(),
    };
    db.transition_mission_status(
        &mid,
        MissionStatus::PausedBudget,
        Some(Some("Budget exceeded")),
        Some(Some(&breach)),
        None,
        None,
    )
    .unwrap();
    db.update_swarm_status(&detail.swarm.id, "paused").unwrap();

    // 1. retry_worker MUST be rejected with Err instructing caller to resume the mission
    let retry_err = retry_worker(&rt, &detail.swarm.id, "analyst", None)
        .await
        .expect_err("PausedBudget swarm mission must reject retry_worker");
    assert!(
        retry_err.to_string().to_ascii_lowercase().contains("resume"),
        "expected error instructing to resume mission, got: {retry_err}"
    );

    // 2. update_swarm_status("active") MUST also be rejected while parent mission is PausedBudget
    let activate_err = update_swarm_status(&rt, &detail.swarm.id, "active")
        .await
        .expect_err("PausedBudget swarm mission must reject activating swarm");
    assert!(
        activate_err.to_string().to_ascii_lowercase().contains("resume"),
        "expected error instructing to resume mission, got: {activate_err}"
    );

    // 3. Even if swarm DB status is forced active, run_coordinator_wakeup MUST NOT execute
    db.update_swarm_status(&detail.swarm.id, "active").unwrap();
    let _ = db
        .post_swarm_message(&detail.swarm.id, "analyst", &["coordinator".into()], "@coordinator hello", "update")
        .unwrap();
    schedule_coordinator_wakeup(Arc::clone(&rt), detail.swarm.id.clone(), true);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "run_coordinator_wakeup must NOT wake coordinator when parent mission is PausedBudget"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn f4_7_empty_turn_2_after_done_turn_1_does_not_falsely_mark_done() {
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use async_trait::async_trait;
    use jarvis_core::{HarnessCapabilities, HarnessToolSummary};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::mpsc;

    struct TwoTurnHarness {
        worker_calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl AgentHarness for TwoTurnHarness {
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
            if req.prompt.contains("[Internal Swarm Coordinator Wakeup") {
                return Ok(HarnessTurnResult {
                    session_id: req.session_id,
                    content: "Coordinator noted.".to_string(),
                    reasoning_text: None,
                    already_committed: false,
                    tool_executions: Vec::new(),
                });
            }
            let n = self.worker_calls.fetch_add(1, Ordering::SeqCst);
            let content = if n == 0 {
                "[done] First slice complete".to_string()
            } else {
                // Empty Turn 2 output
                String::new()
            };
            Ok(HarnessTurnResult {
                session_id: req.session_id,
                content,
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

    let worker_calls = Arc::new(AtomicUsize::new(0));
    let harness: Arc<dyn AgentHarness> = Arc::new(TwoTurnHarness {
        worker_calls: Arc::clone(&worker_calls),
    });
    let (dir, db, rt) = make_swarm_test_runtime("f47-turn2-empty", harness);

    let detail = create_swarm(
        &rt,
        CreateSwarmRequest {
            title: Some("Turn 2 Empty Output".to_string()),
            goal: "Verify Turn 2 does not read Turn 1 stale done".to_string(),
            coordinator_thread_id: None,
            working_directory: Some(dir.to_string_lossy().to_string()),
            workers: Vec::new(),
            auto_start_coordinator: false,
        },
    )
    .await
    .unwrap();

    let worker = add_worker(
        &rt,
        &detail.swarm.id,
        AddSwarmWorkerRequest {
            roster_name: "writer".to_string(),
            agent_id: Some("jarvis".to_string()),
            archetype: None,
            role: Some("Writer".to_string()),
            model: None,
            workspace_mode: Some("inherit".to_string()),
            brief: Some("Do slice 1".to_string()),
        },
    )
    .await
    .unwrap();

    // Wait for Turn 1 to mark worker done
    for _ in 0..80 {
        if db.get_swarm_worker(&worker.id).unwrap().unwrap().status == "done" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(db.get_swarm_worker(&worker.id).unwrap().unwrap().status, "done");

    // Ensure Turn 2 `started_at` is strictly later than Turn 1's assistant message timestamp
    tokio::time::sleep(Duration::from_millis(20)).await;

    // Trigger Turn 2 via board mention -> returns empty string ""
    let _ = post_board_message(
        &rt,
        &detail.swarm.id,
        "coordinator",
        "@writer please do follow-up slice 2",
        "user_steer",
    )
    .await
    .unwrap();

    // Wait for Turn 2 to finish
    for _ in 0..80 {
        if worker_calls.load(Ordering::SeqCst) >= 2 {
            let w = db.get_swarm_worker(&worker.id).unwrap().unwrap();
            if w.active_run_id.is_none() && w.status != "working" {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let w_after = db.get_swarm_worker(&worker.id).unwrap().unwrap();
    assert_eq!(
        w_after.status, "waiting",
        "Turn 2 with empty output must NOT inherit Turn 1's stale [done] status"
    );
    assert!(
        !w_after
            .last_summary
            .as_deref()
            .unwrap_or("")
            .contains("First slice complete"),
        "Turn 2 summary must not copy Turn 1's stale assistant reply: {:?}",
        w_after.last_summary
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn f4_7_stop_worker_and_update_budget_dispatch_queued_waiting_peers() {
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use crate::missions::MissionService;
    use async_trait::async_trait;
    use jarvis_core::{
        CreateMissionRequest, HarnessCapabilities, HarnessToolSummary, MissionBudget, MissionMode,
        MissionSource, UpdateMissionBudgetRequest,
    };
    use tokio::sync::mpsc;

    struct BlockingAlphaHarness;

    #[async_trait]
    impl AgentHarness for BlockingAlphaHarness {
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
            if req.prompt.contains("worker `@alpha`") || req.prompt.contains("worker `@gamma`") {
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
            Ok(HarnessTurnResult {
                session_id: req.session_id,
                content: "[done] finished slice".to_string(),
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

    let harness: Arc<dyn AgentHarness> = Arc::new(BlockingAlphaHarness);
    let (dir, db, rt) = make_swarm_test_runtime("f47-queue-drain", harness);
    let svc = MissionService::new(Arc::clone(&rt));

    let mut budget = MissionBudget::quick();
    budget.max_workers = Some(1);
    let created = svc
        .create_mission(
            CreateMissionRequest {
                title: Some("Max Workers 1 Queue".to_string()),
                goal: "Test queued waiting worker dispatch".to_string(),
                mode: MissionMode::Swarm,
                source: Some(MissionSource::Manual),
                source_ref: None,
                idempotency_key: None,
                owner_agent_id: Some("jarvis".to_string()),
                coordinator_thread_id: None,
                working_directory: Some(dir.to_string_lossy().to_string()),
                model: None,
                autonomy_tier: None,
                priority: None,
                budget: Some(budget),
                workers: vec![
                    AddSwarmWorkerRequest {
                        roster_name: "alpha".to_string(),
                        agent_id: Some("jarvis".to_string()),
                        archetype: None,
                        role: Some("Alpha".to_string()),
                        model: None,
                        workspace_mode: Some("inherit".to_string()),
                        brief: Some("Hold slot 1".to_string()),
                    },
                    AddSwarmWorkerRequest {
                        roster_name: "beta".to_string(),
                        agent_id: Some("jarvis".to_string()),
                        archetype: None,
                        role: Some("Beta".to_string()),
                        model: None,
                        workspace_mode: Some("inherit".to_string()),
                        brief: Some("Wait for slot 1".to_string()),
                    },
                ],
                task_ids: Vec::new(),
                auto_start: true,
                metadata: json!({}),
            },
            None,
        )
        .await
        .unwrap();

    let sid = created.mission.swarm_id.clone().expect("swarm id");

    // Alpha holds the single slot; Beta must be queued in "waiting"
    let alpha = db.find_swarm_worker(&sid, "alpha").unwrap().unwrap();
    let beta = db.find_swarm_worker(&sid, "beta").unwrap().unwrap();
    assert_eq!(alpha.status, "working");
    assert_eq!(beta.status, "waiting");

    // Stop alpha -> must automatically dispatch queued beta!
    let _ = stop_worker(&rt, &sid, "alpha").await.unwrap();

    let mut beta_status = String::new();
    for _ in 0..80 {
        beta_status = db.get_swarm_worker(&beta.id).unwrap().unwrap().status;
        if beta_status == "done" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        beta_status, "done",
        "stopping a working worker under max_workers=1 must dispatch queued waiting peer"
    );

    // Part 2: Raising max_workers via update_budget also dispatches a queued waiting worker
    let _gamma = add_worker(
        &rt,
        &sid,
        AddSwarmWorkerRequest {
            roster_name: "gamma".to_string(),
            agent_id: Some("jarvis".to_string()),
            archetype: None,
            role: Some("Gamma".to_string()),
            model: None,
            workspace_mode: Some("inherit".to_string()),
            brief: Some("Hold slot 1 again".to_string()),
        },
    )
    .await
    .unwrap();
    let delta = add_worker(
        &rt,
        &sid,
        AddSwarmWorkerRequest {
            roster_name: "delta".to_string(),
            agent_id: Some("jarvis".to_string()),
            archetype: None,
            role: Some("Delta".to_string()),
            model: None,
            workspace_mode: Some("inherit".to_string()),
            brief: Some("Queued until max_workers raised".to_string()),
        },
    )
    .await
    .unwrap();
    assert_eq!(db.get_swarm_worker(&delta.id).unwrap().unwrap().status, "waiting");

    let _ = svc
        .update_budget(
            &created.mission.id,
            UpdateMissionBudgetRequest {
                max_workers: Some(2),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let mut delta_status = String::new();
    for _ in 0..80 {
        delta_status = db.get_swarm_worker(&delta.id).unwrap().unwrap().status;
        if delta_status == "done" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        delta_status, "done",
        "raising max_workers via update_budget must dispatch queued waiting worker"
    );

    let _ = stop_worker(&rt, &sid, "gamma").await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn f4_7_overlapping_schedule_coordinator_wakeup_preserves_immediate_wakeup() {
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use async_trait::async_trait;
    use jarvis_core::{
        BusEvent, CorrelationContext, EventKind, HarnessCapabilities, HarnessToolSummary, RunStatus,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::mpsc;

    struct CoordWakeHarness {
        coord_wakes: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl AgentHarness for CoordWakeHarness {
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
            if req.prompt.contains("[Internal Swarm Coordinator Wakeup") {
                self.coord_wakes.fetch_add(1, Ordering::SeqCst);
            }
            Ok(HarnessTurnResult {
                session_id: req.session_id,
                content: "Synthesized.".to_string(),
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

    let coord_wakes = Arc::new(AtomicUsize::new(0));
    let harness: Arc<dyn AgentHarness> = Arc::new(CoordWakeHarness {
        coord_wakes: Arc::clone(&coord_wakes),
    });
    let (dir, db, rt) = make_swarm_test_runtime("f47-overlap-wake", harness);

    let detail = create_swarm(
        &rt,
        CreateSwarmRequest {
            title: Some("Overlap Wakeup".to_string()),
            goal: "Preserve immediate wakeup while lock is held".to_string(),
            coordinator_thread_id: None,
            working_directory: Some(dir.to_string_lossy().to_string()),
            workers: Vec::new(),
            auto_start_coordinator: false,
        },
    )
    .await
    .unwrap();
    let coord_tid = detail
        .swarm
        .coordinator_thread_id
        .clone()
        .expect("coordinator thread");
    let worker = add_worker(
        &rt,
        &detail.swarm.id,
        AddSwarmWorkerRequest {
            roster_name: "peer".to_string(),
            agent_id: Some("jarvis".to_string()),
            archetype: None,
            role: Some("Peer".to_string()),
            model: None,
            workspace_mode: Some("inherit".to_string()),
            brief: None,
        },
    )
    .await
    .unwrap();

    // Post an unread message for coordinator and create an active coordinator run so Pass #1 blocks inside run_coordinator_wakeup
    let _ = db
        .post_swarm_message(
            &detail.swarm.id,
            "peer",
            &["coordinator".to_string()],
            "@coordinator update",
            "update",
        )
        .unwrap();
    let blocking_run = db
        .create_run("jarvis", &coord_tid, "corr-block", "test")
        .unwrap();

    // Pass #1: non-immediate wakeup acquires coordinator_wake_locks and waits for `blocking_run`
    schedule_coordinator_wakeup(Arc::clone(&rt), detail.swarm.id.clone(), false);
    for _ in 0..60 {
        if rt
            .mission_coord
            .coordinator_wake_locks
            .lock()
            .await
            .contains(&detail.swarm.id)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // While Pass #1 holds the lock, mark peer as "working" (so Pass #1 with force_immediate=false
    // will skip waking!) and schedule an overlapping immediate wakeup (`force_immediate = true`).
    db.update_swarm_worker_state(&worker.id, Some("working"), Some(Some("live-peer-run")), None, None)
        .unwrap();
    schedule_coordinator_wakeup(Arc::clone(&rt), detail.swarm.id.clone(), true);
    for _ in 0..60 {
        if rt
            .mission_coord
            .coordinator_wake_pending
            .lock()
            .await
            .get(&detail.swarm.id)
            == Some(&true)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Complete blocking_run -> Pass #1 wakes, sees working_count==1 & force_immediate==false -> skips;
    // then pending immediate wakeup MUST run Pass #2 with force_immediate==true and wake coordinator!
    db.update_run(&blocking_run.id, RunStatus::Completed, 0, None)
        .unwrap();
    let _ = rt.bus.publish(BusEvent::new(
        format!("thread.{coord_tid}.run"),
        EventKind::AgentRunCompleted,
        Some("jarvis".to_string()),
        Some(coord_tid.clone()),
        Some(blocking_run.id.clone()),
        CorrelationContext::root(),
        json!({}),
    ));

    for _ in 0..100 {
        if coord_wakes.load(Ordering::SeqCst) >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        coord_wakes.load(Ordering::SeqCst),
        1,
        "overlapping schedule_coordinator_wakeup(true) must NOT be dropped while non-immediate wakeup holds lock"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn f1_3_recover_orphaned_swarms_on_startup_handles_more_than_100_swarms_and_watchdog_prunes() {
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use async_trait::async_trait;
    use jarvis_core::{
        BusEvent, CorrelationContext, EventKind, HarnessCapabilities, HarnessToolSummary,
    };
    use std::collections::HashSet;
    use tokio::sync::mpsc;

    struct NoopHarness;
    #[async_trait]
    impl AgentHarness for NoopHarness {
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

    let harness: Arc<dyn AgentHarness> = Arc::new(NoopHarness);
    let (dir, db, rt) = make_swarm_test_runtime("f13-105-swarms", harness);

    // Create 105 active swarms where the VERY OLDEST swarm (#0) has a stuck "working" worker
    let oldest_swarm = db
        .create_swarm("Oldest Swarm 0", "Goal 0", None, None)
        .unwrap();
    let oldest_thread = db
        .create_thread("jarvis", "Oldest Worker Thread")
        .unwrap();
    let oldest_worker = db
        .add_swarm_worker(
            &oldest_swarm.id,
            "oldest-worker",
            "jarvis",
            "Worker",
            None,
            "inherit",
            None,
            &oldest_thread.id,
        )
        .unwrap();
    db.update_swarm_worker_state(
        &oldest_worker.id,
        Some("working"),
        Some(Some("dead-run-oldest")),
        None,
        None,
    )
    .unwrap();

    for i in 1..105 {
        let _ = db
            .create_swarm(&format!("Swarm {i}"), &format!("Goal {i}"), None, None)
            .unwrap();
    }

    // Confirm list_swarms() truncates at 100 while list_active_swarms() returns all 105
    assert_eq!(db.list_swarms().unwrap().len(), 100);
    assert_eq!(db.list_active_swarms().unwrap().len(), 105);

    // Startup orphan recovery must recover the oldest swarm's worker beyond LIMIT 100
    recover_orphaned_swarms_on_startup(&rt);
    let recovered = db.get_swarm_worker(&oldest_worker.id).unwrap().unwrap();
    assert_eq!(recovered.status, "error");
    assert_eq!(recovered.active_run_id, None);
    assert!(recovered
        .last_summary
        .as_deref()
        .unwrap_or("")
        .contains("Interrupted by daemon restart"));

    // Verify watchdog tick invokes prune_old_events (old event beyond 30d gets pruned)
    let mut old_ev = BusEvent::new(
        "test.old",
        EventKind::CustomTopic,
        None,
        None,
        None,
        CorrelationContext::root(),
        json!({}),
    );
    old_ev.created_at = Utc::now() - chrono::Duration::days(45);
    db.insert_event(&old_ev).unwrap();
    assert!(!db.list_events(10).unwrap().is_empty());

    let mut alerted = HashSet::new();
    run_swarm_watchdog_tick(&rt, &mut alerted).await;
    assert!(
        db.list_events(10)
            .unwrap()
            .into_iter()
            .all(|e| e.id != old_ev.id),
        "watchdog tick must invoke prune_old_events(30, 50_000)"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn f10_4_swarm_mission_shares_single_correlation_id_across_lifecycle_and_workers() {
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use crate::missions::MissionService;
    use async_trait::async_trait;
    use jarvis_core::{
        CreateMissionRequest, EventKind, HarnessCapabilities, HarnessToolSummary, MissionMode,
        MissionSource,
    };
    use tokio::sync::mpsc;

    struct DoneHarness;
    #[async_trait]
    impl AgentHarness for DoneHarness {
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
                content: "[done] Correlation trace complete".to_string(),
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

    let harness: Arc<dyn AgentHarness> = Arc::new(DoneHarness);
    let (dir, db, rt) = make_swarm_test_runtime("f104-correlation", harness);
    let svc = MissionService::new(Arc::clone(&rt));

    let created = svc
        .create_mission(
            CreateMissionRequest {
                title: Some("Correlated Swarm Mission".to_string()),
                goal: "Verify unified trace correlation_id".to_string(),
                mode: MissionMode::Swarm,
                source: Some(MissionSource::Manual),
                source_ref: None,
                idempotency_key: None,
                owner_agent_id: Some("jarvis".to_string()),
                coordinator_thread_id: None,
                working_directory: Some(dir.to_string_lossy().to_string()),
                model: None,
                autonomy_tier: None,
                priority: None,
                budget: None,
                workers: vec![AddSwarmWorkerRequest {
                    roster_name: "tracer".to_string(),
                    agent_id: Some("jarvis".to_string()),
                    archetype: None,
                    role: Some("Tracer".to_string()),
                    model: None,
                    workspace_mode: Some("inherit".to_string()),
                    brief: Some("Execute traced slice".to_string()),
                }],
                task_ids: Vec::new(),
                auto_start: true,
                metadata: json!({}),
            },
            None,
        )
        .await
        .unwrap();

    let mission = created.mission;
    let sid = mission.swarm_id.clone().expect("swarm id");
    let worker = db.find_swarm_worker(&sid, "tracer").unwrap().unwrap();

    // Wait for worker turn to complete
    for _ in 0..80 {
        if db.get_swarm_worker(&worker.id).unwrap().unwrap().status == "done" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let trace_events = db
        .list_events_by_correlation(&mission.correlation_id, 500)
        .unwrap();
    let has_kind = |k: EventKind| trace_events.iter().any(|e| e.kind == k);

    assert!(
        has_kind(EventKind::MissionCreated),
        "MissionCreated must carry mission.correlation_id"
    );
    assert!(
        has_kind(EventKind::SwarmCreated),
        "SwarmCreated must carry mission.correlation_id"
    );
    assert!(
        trace_events
            .iter()
            .any(|e| e.kind == EventKind::AgentRunStarted
                && e.thread_id.as_deref() == Some(worker.thread_id.as_str())),
        "worker AgentRunStarted must carry mission.correlation_id"
    );
    assert!(
        has_kind(EventKind::SwarmWorkerUpdated),
        "SwarmWorkerUpdated must carry mission.correlation_id"
    );
    assert!(
        trace_events
            .iter()
            .any(|e| e.kind == EventKind::MissionStepUpdated
                && e.payload
                    .get("step")
                    .and_then(|s| s.get("status"))
                    .and_then(|s| s.as_str())
                    == Some("completed")),
        "terminal MissionStepUpdated must carry mission.correlation_id"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn stop_worker_clears_worktree_path_and_retry_worker_recreates_valid_worktree() {
    use crate::bus::EventBus;
    use crate::db::Database;
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use crate::mcp_store::McpStore;
    use crate::wiki::KnowledgeBase;
    use async_trait::async_trait;
    use jarvis_core::{HarnessCapabilities, HarnessToolSummary, JarvisConfig};
    use std::process::Command;
    use tokio::sync::mpsc;

    struct NoopHarness;
    #[async_trait]
    impl AgentHarness for NoopHarness {
        fn name(&self) -> &str {
            "noop"
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                filesystem: true,
                shell: true,
                mcp: false,
                subagents: false,
                streaming: false,
                approvals: false,
                clarifications: false,
                infinite_sessions: false,
            }
        }
        async fn list_builtin_tools(&self) -> anyhow::Result<Vec<HarnessToolSummary>> {
            Ok(Vec::new())
        }
        async fn send_turn(
            &self,
            req: HarnessTurnRequest,
            _tx: mpsc::UnboundedSender<HarnessEvent>,
        ) -> anyhow::Result<HarnessTurnResult> {
            Ok(HarnessTurnResult {
                session_id: req.session_id,
                content: "@coordinator [done] Resumed cleanly.".to_string(),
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
        async fn configure_session(&self, _: &str, _: Option<&str>, _: Option<&str>) -> anyhow::Result<()> {
            Ok(())
        }
        async fn respond_user_input(&self, _: &str, _: String, _: bool, _: bool) -> anyhow::Result<()> {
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

    let dir = std::env::temp_dir().join(format!("jarvis-swarm-f49-stop-retry-{}", uuid::Uuid::new_v4()));
    let repo_dir = dir.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();

    let git_ok = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git_ok(&["init"]);
    git_ok(&["config", "user.name", "Test User"]);
    git_ok(&["config", "user.email", "test@example.com"]);
    std::fs::write(repo_dir.join("README.md"), "base\n").unwrap();
    git_ok(&["add", "-A"]);
    git_ok(&["commit", "-m", "Initial commit"]);

    let mut cfg = JarvisConfig::default();
    cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
    cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
    cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
    cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();

    let jarvis_dir = dir.join("agents").join("jarvis");
    std::fs::create_dir_all(&jarvis_dir).unwrap();
    std::fs::write(
        jarvis_dir.join("AGENT.md"),
        "---\nid: jarvis\nname: Jarvis\nversion: 1.0.0\ndescription: Primary assistant\nenabled: true\ntriggers:\n  - type: manual\n---\n\n# Jarvis\n",
    )
    .unwrap();

    let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
    let bus = Arc::new(EventBus::new(db.clone(), 3));
    let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
    let kb = Arc::new(KnowledgeBase::open(dir.join("knowledge")).unwrap());
    let agents = jarvis_core::agent::load_agents_from_dir(&dir.join("agents")).unwrap();
    let harness: Arc<dyn AgentHarness> = Arc::new(NoopHarness);
    let rt = Arc::new(AgentRuntime::new(
        cfg,
        db.clone(),
        bus,
        harness,
        mcp_store,
        kb,
        agents,
    ));

    let repo_dir_str = repo_dir.to_string_lossy().to_string();
    let detail = create_swarm(
        &rt,
        CreateSwarmRequest {
            title: Some("Stop Retry Worktree Test".to_string()),
            goal: "Verify stop_worker clears worktree_path and retry_worker recreates it".to_string(),
            coordinator_thread_id: None,
            working_directory: Some(repo_dir_str.clone()),
            workers: Vec::new(),
            auto_start_coordinator: false,
        },
    )
    .await
    .unwrap();

    let worker = add_worker(
        &rt,
        &detail.swarm.id,
        AddSwarmWorkerRequest {
            roster_name: "coder".to_string(),
            agent_id: Some("jarvis".to_string()),
            archetype: None,
            role: Some("Coder".to_string()),
            model: None,
            workspace_mode: Some("worktree".to_string()),
            brief: None,
        },
    )
    .await
    .unwrap();

    let orig_wt = worker
        .worktree_path
        .clone()
        .expect("worktree should be created");
    assert!(PathBuf::from(&orig_wt).is_dir());
    assert_eq!(
        db.get_thread(&worker.thread_id)
            .unwrap()
            .unwrap()
            .working_directory
            .as_deref(),
        Some(orig_wt.as_str())
    );

    // Stop worker -> worktree directory removed, worktree_path cleared, thread working_directory reset
    let stopped = stop_worker(&rt, &detail.swarm.id, "coder").await.unwrap();
    assert_eq!(stopped.status, "stopped");
    assert!(
        stopped.worktree_path.is_none(),
        "worktree_path must be cleared when worktree is removed on stop"
    );
    assert!(
        !PathBuf::from(&orig_wt).exists(),
        "worktree directory must be removed from disk"
    );
    let thread_after_stop = db.get_thread(&worker.thread_id).unwrap().unwrap();
    assert_eq!(
        thread_after_stop.working_directory.as_deref(),
        Some(repo_dir_str.as_str()),
        "worker thread working_directory must reset to swarm base working directory"
    );
    assert!(PathBuf::from(
        thread_after_stop
            .working_directory
            .as_deref()
            .expect("base workdir")
    )
    .is_dir());

    // Retry worker -> worktree recreated cleanly and both swarm_workers.worktree_path and thread working_directory updated
    let retried = retry_worker(&rt, &detail.swarm.id, "coder", Some("Continue task"))
        .await
        .unwrap();
    let recreated_wt = retried
        .worktree_path
        .clone()
        .expect("retry_worker must recreate missing worktree");
    assert!(
        PathBuf::from(&recreated_wt).is_dir(),
        "recreated worktree must exist on disk"
    );
    let thread_after_retry = db.get_thread(&worker.thread_id).unwrap().unwrap();
    let retry_wd = thread_after_retry
        .working_directory
        .as_deref()
        .expect("thread working_directory must be set");
    assert_eq!(retry_wd, recreated_wt.as_str());
    assert!(
        PathBuf::from(retry_wd).is_dir(),
        "retried worker thread working_directory must exist on disk"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn merge_worker_worktree_with_cleanup_clears_worktree_path_and_resets_thread_workdir() {
    use crate::bus::EventBus;
    use crate::db::Database;
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use crate::mcp_store::McpStore;
    use crate::wiki::KnowledgeBase;
    use async_trait::async_trait;
    use jarvis_core::{HarnessCapabilities, HarnessToolSummary, JarvisConfig};
    use std::process::Command;
    use tokio::sync::mpsc;

    struct NoopHarness;
    #[async_trait]
    impl AgentHarness for NoopHarness {
        fn name(&self) -> &str {
            "noop"
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                filesystem: true,
                shell: true,
                mcp: false,
                subagents: false,
                streaming: false,
                approvals: false,
                clarifications: false,
                infinite_sessions: false,
            }
        }
        async fn list_builtin_tools(&self) -> anyhow::Result<Vec<HarnessToolSummary>> {
            Ok(Vec::new())
        }
        async fn send_turn(
            &self,
            req: HarnessTurnRequest,
            _tx: mpsc::UnboundedSender<HarnessEvent>,
        ) -> anyhow::Result<HarnessTurnResult> {
            Ok(HarnessTurnResult {
                session_id: req.session_id,
                content: String::new(),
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
        async fn configure_session(&self, _: &str, _: Option<&str>, _: Option<&str>) -> anyhow::Result<()> {
            Ok(())
        }
        async fn respond_user_input(&self, _: &str, _: String, _: bool, _: bool) -> anyhow::Result<()> {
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

    let dir = std::env::temp_dir().join(format!("jarvis-swarm-f49-merge-clean-{}", uuid::Uuid::new_v4()));
    let repo_dir = dir.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();

    let git_ok = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git_ok(&["init"]);
    git_ok(&["config", "user.name", "Test User"]);
    git_ok(&["config", "user.email", "test@example.com"]);
    std::fs::write(repo_dir.join("README.md"), "base\n").unwrap();
    git_ok(&["add", "-A"]);
    git_ok(&["commit", "-m", "Initial commit"]);

    let mut cfg = JarvisConfig::default();
    cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
    cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
    cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
    cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();

    let jarvis_dir = dir.join("agents").join("jarvis");
    std::fs::create_dir_all(&jarvis_dir).unwrap();
    std::fs::write(
        jarvis_dir.join("AGENT.md"),
        "---\nid: jarvis\nname: Jarvis\nversion: 1.0.0\ndescription: Primary assistant\nenabled: true\ntriggers:\n  - type: manual\n---\n\n# Jarvis\n",
    )
    .unwrap();

    let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
    let bus = Arc::new(EventBus::new(db.clone(), 3));
    let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
    let kb = Arc::new(KnowledgeBase::open(dir.join("knowledge")).unwrap());
    let agents = jarvis_core::agent::load_agents_from_dir(&dir.join("agents")).unwrap();
    let harness: Arc<dyn AgentHarness> = Arc::new(NoopHarness);
    let rt = Arc::new(AgentRuntime::new(
        cfg,
        db.clone(),
        bus,
        harness,
        mcp_store,
        kb,
        agents,
    ));

    let repo_dir_str = repo_dir.to_string_lossy().to_string();
    let detail = create_swarm(
        &rt,
        CreateSwarmRequest {
            title: Some("Merge Cleanup Sync Test".to_string()),
            goal: "Verify merge cleanup clears worktree_path and resets thread working_directory".to_string(),
            coordinator_thread_id: None,
            working_directory: Some(repo_dir_str.clone()),
            workers: Vec::new(),
            auto_start_coordinator: false,
        },
    )
    .await
    .unwrap();

    let worker = add_worker(
        &rt,
        &detail.swarm.id,
        AddSwarmWorkerRequest {
            roster_name: "builder".to_string(),
            agent_id: Some("jarvis".to_string()),
            archetype: None,
            role: Some("Builder".to_string()),
            model: None,
            workspace_mode: Some("worktree".to_string()),
            brief: None,
        },
    )
    .await
    .unwrap();

    let wt_path = PathBuf::from(worker.worktree_path.as_ref().expect("worktree created"));
    std::fs::write(wt_path.join("merged.txt"), "ok\n").unwrap();

    let merged = merge_worker_worktree(
        &rt,
        &detail.swarm.id,
        "builder",
        MergeSwarmWorktreeRequest {
            commit_message: Some("Merge builder".to_string()),
            cleanup_worktree: true,
        },
    )
    .await
    .unwrap();
    assert!(merged.merged, "expected merge to succeed: {:?}", merged);
    assert!(!wt_path.exists(), "worktree directory must be removed");

    let refreshed_worker = db.get_swarm_worker(&worker.id).unwrap().unwrap();
    assert!(
        refreshed_worker.worktree_path.is_none(),
        "swarm_workers.worktree_path must be cleared after cleanup_worktree: true"
    );
    let refreshed_thread = db.get_thread(&worker.thread_id).unwrap().unwrap();
    assert_eq!(
        refreshed_thread.working_directory.as_deref(),
        Some(repo_dir_str.as_str()),
        "worker thread working_directory must be reset to swarm base working_directory"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn concurrent_merge_worker_worktree_serializes_without_git_index_lock_races() {
    use crate::bus::EventBus;
    use crate::db::Database;
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use crate::mcp_store::McpStore;
    use crate::wiki::KnowledgeBase;
    use async_trait::async_trait;
    use jarvis_core::{HarnessCapabilities, HarnessToolSummary, JarvisConfig};
    use std::process::Command;
    use tokio::sync::{mpsc, Barrier};

    struct NoopHarness;
    #[async_trait]
    impl AgentHarness for NoopHarness {
        fn name(&self) -> &str {
            "noop"
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                filesystem: true,
                shell: true,
                mcp: false,
                subagents: false,
                streaming: false,
                approvals: false,
                clarifications: false,
                infinite_sessions: false,
            }
        }
        async fn list_builtin_tools(&self) -> anyhow::Result<Vec<HarnessToolSummary>> {
            Ok(Vec::new())
        }
        async fn send_turn(
            &self,
            req: HarnessTurnRequest,
            _tx: mpsc::UnboundedSender<HarnessEvent>,
        ) -> anyhow::Result<HarnessTurnResult> {
            Ok(HarnessTurnResult {
                session_id: req.session_id,
                content: String::new(),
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
        async fn configure_session(&self, _: &str, _: Option<&str>, _: Option<&str>) -> anyhow::Result<()> {
            Ok(())
        }
        async fn respond_user_input(&self, _: &str, _: String, _: bool, _: bool) -> anyhow::Result<()> {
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

    let dir = std::env::temp_dir().join(format!("jarvis-swarm-f49-concurrent-{}", uuid::Uuid::new_v4()));
    let repo_dir = dir.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();

    let git_ok = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git_ok(&["init"]);
    git_ok(&["config", "user.name", "Test User"]);
    git_ok(&["config", "user.email", "test@example.com"]);
    std::fs::write(repo_dir.join("README.md"), "base\n").unwrap();
    git_ok(&["add", "-A"]);
    git_ok(&["commit", "-m", "Initial commit"]);

    let mut cfg = JarvisConfig::default();
    cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
    cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
    cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
    cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();

    let jarvis_dir = dir.join("agents").join("jarvis");
    std::fs::create_dir_all(&jarvis_dir).unwrap();
    std::fs::write(
        jarvis_dir.join("AGENT.md"),
        "---\nid: jarvis\nname: Jarvis\nversion: 1.0.0\ndescription: Primary assistant\nenabled: true\ntriggers:\n  - type: manual\n---\n\n# Jarvis\n",
    )
    .unwrap();

    let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
    let bus = Arc::new(EventBus::new(db.clone(), 3));
    let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
    let kb = Arc::new(KnowledgeBase::open(dir.join("knowledge")).unwrap());
    let agents = jarvis_core::agent::load_agents_from_dir(&dir.join("agents")).unwrap();
    let harness: Arc<dyn AgentHarness> = Arc::new(NoopHarness);
    let rt = Arc::new(AgentRuntime::new(
        cfg,
        db.clone(),
        bus,
        harness,
        mcp_store,
        kb,
        agents,
    ));

    let repo_dir_str = repo_dir.to_string_lossy().to_string();
    let detail = create_swarm(
        &rt,
        CreateSwarmRequest {
            title: Some("Concurrent Merge Serialization Test".to_string()),
            goal: "Merge 4 worktrees concurrently without git index lock races".to_string(),
            coordinator_thread_id: None,
            working_directory: Some(repo_dir_str.clone()),
            workers: Vec::new(),
            auto_start_coordinator: false,
        },
    )
    .await
    .unwrap();

    let worker_names = ["alpha", "beta", "gamma", "delta"];
    let mut worker_ids = Vec::new();
    for name in worker_names {
        let w = add_worker(
            &rt,
            &detail.swarm.id,
            AddSwarmWorkerRequest {
                roster_name: name.to_string(),
                agent_id: Some("jarvis".to_string()),
                archetype: None,
                role: Some("Coder".to_string()),
                model: None,
                workspace_mode: Some("worktree".to_string()),
                brief: None,
            },
        )
        .await
        .unwrap();
        let wt = PathBuf::from(w.worktree_path.as_ref().expect("worktree created"));
        std::fs::write(wt.join(format!("{name}.txt")), format!("output from {name}\n")).unwrap();
        worker_ids.push(w.id);
    }

    let barrier = Arc::new(Barrier::new(worker_names.len()));
    let mut handles = Vec::new();
    for name in worker_names {
        let rt_c = Arc::clone(&rt);
        let sid = detail.swarm.id.clone();
        let b = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            b.wait().await;
            merge_worker_worktree(
                &rt_c,
                &sid,
                name,
                MergeSwarmWorktreeRequest {
                    commit_message: Some(format!("Merge {name}")),
                    cleanup_worktree: true,
                },
            )
            .await
        }));
    }

    for h in handles {
        let res = h
            .await
            .expect("join concurrent merge task")
            .expect("concurrent merge must not fail on .git/index.lock");
        assert!(res.merged, "expected merge to succeed: {:?}", res);
        assert!(res.conflicts.is_empty());
    }

    for name in worker_names {
        let merged_file = repo_dir.join(format!("{name}.txt"));
        assert!(
            merged_file.is_file(),
            "expected merged file {} in main repo",
            merged_file.display()
        );
        assert_eq!(
            std::fs::read_to_string(&merged_file).unwrap().trim(),
            format!("output from {name}")
        );
    }
    for wid in worker_ids {
        let w = db.get_swarm_worker(&wid).unwrap().unwrap();
        assert!(
            w.worktree_path.is_none(),
            "worktree_path must be cleared after concurrent merge cleanup"
        );
        let t = db.get_thread(&w.thread_id).unwrap().unwrap();
        assert_eq!(t.working_directory.as_deref(), Some(repo_dir_str.as_str()));
    }
    assert!(
        rt.worktree_merge_locks.lock().unwrap().is_empty(),
        "per-repo worktree merge locks map must be pruned when no waiters remain"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn board_pagination_returns_latest_messages_and_pages_backwards() {
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use async_trait::async_trait;
    use jarvis_core::{HarnessCapabilities, HarnessToolSummary};
    use tokio::sync::mpsc;

    struct NoopHarness;
    #[async_trait]
    impl AgentHarness for NoopHarness {
        fn name(&self) -> &str { "copilot" }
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
        async fn list_builtin_tools(&self) -> Result<Vec<HarnessToolSummary>> { Ok(Vec::new()) }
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
        async fn respond_permission(&self, _: &str, _: bool, _: &str, _: Option<String>) -> Result<()> { Ok(()) }
        async fn configure_session(&self, _: &str, _: Option<&str>, _: Option<&str>) -> Result<()> { Ok(()) }
        async fn respond_user_input(&self, _: &str, _: String, _: bool, _: bool) -> Result<()> { Ok(()) }
        async fn respond_tool_invocation(&self, _: &str, _: bool, _: String, _: Option<String>) -> Result<()> { Ok(()) }
        async fn cancel_session(&self, _: &str, _: Option<&str>) -> Result<()> { Ok(()) }
        async fn delete_session(&self, _: &str) -> Result<()> { Ok(()) }
    }

    let (dir, db, rt) = make_swarm_test_runtime("board-pagination", Arc::new(NoopHarness));
    let detail = create_swarm(
        &rt,
        CreateSwarmRequest {
            title: Some("Pagination Test".to_string()),
            goal: "Verify >200 board messages are never truncated".to_string(),
            coordinator_thread_id: None,
            working_directory: Some(dir.to_string_lossy().to_string()),
            workers: Vec::new(),
            auto_start_coordinator: false,
        },
    )
    .await
    .unwrap();

    let initial_seq = detail.messages.last().map(|m| m.seq).unwrap_or(0);
    for i in 1..=205 {
        db.post_swarm_message(
            &detail.swarm.id,
            "coordinator",
            &[],
            &format!("msg #{i}"),
            "update",
        )
        .unwrap();
    }
    let total_seq = initial_seq + 205;
    let first_latest_seq = total_seq - 199;

    // Default detail returns latest 200 messages in ascending order (never dropping #201+)
    let latest = get_swarm_detail(&rt, &detail.swarm.id).unwrap().unwrap();
    assert_eq!(latest.messages.len(), 200);
    assert_eq!(latest.messages.first().unwrap().seq, first_latest_seq);
    assert_eq!(latest.messages.last().unwrap().seq, total_seq);

    // Paginating backwards before first_latest_seq returns seq 1..first_latest_seq in ascending order
    let older = get_swarm_detail_paginated(&rt, &detail.swarm.id, Some(first_latest_seq), 10)
        .unwrap()
        .unwrap();
    assert_eq!(older.messages.len(), (first_latest_seq - 1) as usize);
    assert_eq!(older.messages.first().unwrap().seq, 1);
    assert_eq!(older.messages.last().unwrap().seq, first_latest_seq - 1);

    // Coordinator prompt includes @verifier & disjoint ownership guidance
    let prompt = build_coordinator_prompt(&rt, &latest.swarm);
    assert!(prompt.contains("@verifier"));
    assert!(prompt.contains("disjoint file ownership"));
    assert!(prompt.contains("Stay out of direct code edits"));
    assert!(prompt.contains("@all"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn worktree_refuses_downgrade_tracks_base_commit_and_guards_dirty_main() {
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use async_trait::async_trait;
    use jarvis_core::{HarnessCapabilities, HarnessToolSummary};
    use tokio::sync::mpsc;

    struct NoopHarness;
    #[async_trait]
    impl AgentHarness for NoopHarness {
        fn name(&self) -> &str { "copilot" }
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
        async fn list_builtin_tools(&self) -> Result<Vec<HarnessToolSummary>> { Ok(Vec::new()) }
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
        async fn respond_permission(&self, _: &str, _: bool, _: &str, _: Option<String>) -> Result<()> { Ok(()) }
        async fn configure_session(&self, _: &str, _: Option<&str>, _: Option<&str>) -> Result<()> { Ok(()) }
        async fn respond_user_input(&self, _: &str, _: String, _: bool, _: bool) -> Result<()> { Ok(()) }
        async fn respond_tool_invocation(&self, _: &str, _: bool, _: String, _: Option<String>) -> Result<()> { Ok(()) }
        async fn cancel_session(&self, _: &str, _: Option<&str>) -> Result<()> { Ok(()) }
        async fn delete_session(&self, _: &str) -> Result<()> { Ok(()) }
    }

    let (dir, db, rt) = make_swarm_test_runtime("worktree-reliability", Arc::new(NoopHarness));

    // 1. Non-git directory MUST fail rather than silently downgrading to inherit
    let non_git_dir = dir.join("not-a-repo");
    std::fs::create_dir_all(&non_git_dir).unwrap();
    let non_git_swarm = create_swarm(
        &rt,
        CreateSwarmRequest {
            title: Some("Non-Git".to_string()),
            goal: "Test worktree error".to_string(),
            coordinator_thread_id: None,
            working_directory: Some(non_git_dir.to_string_lossy().to_string()),
            workers: Vec::new(),
            auto_start_coordinator: false,
        },
    )
    .await
    .unwrap();
    let err = add_worker(
        &rt,
        &non_git_swarm.swarm.id,
        AddSwarmWorkerRequest {
            roster_name: "editor".to_string(),
            agent_id: Some("jarvis".to_string()),
            archetype: None,
            role: Some("Editor".to_string()),
            model: None,
            workspace_mode: Some("worktree".to_string()),
            brief: None,
        },
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains("not a git repository"),
        "expected clear non-git error, got: {err}"
    );

    // 2. Real git repo: base_commit_sha recorded, .jarvis-worktrees/ excluded, Worker B diff accurate after Worker A merges
    let repo_dir = dir.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let run_git = |cwd: &PathBuf, args: &[&str]| {
        let out = Command::new("git").arg("-C").arg(cwd).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    run_git(&repo_dir, &["init"]);
    run_git(&repo_dir, &["config", "user.name", "Test"]);
    run_git(&repo_dir, &["config", "user.email", "test@local"]);
    std::fs::write(repo_dir.join("base.txt"), "initial\n").unwrap();
    run_git(&repo_dir, &["add", "."]);
    run_git(&repo_dir, &["commit", "-m", "initial"]);
    let initial_sha = run_git(&repo_dir, &["rev-parse", "HEAD"]);

    let swarm = create_swarm(
        &rt,
        CreateSwarmRequest {
            title: Some("Parallel Worktrees".to_string()),
            goal: "Two workers edit disjoint files".to_string(),
            coordinator_thread_id: None,
            working_directory: Some(repo_dir.to_string_lossy().to_string()),
            workers: Vec::new(),
            auto_start_coordinator: false,
        },
    )
    .await
    .unwrap();

    let worker_a = add_worker(
        &rt,
        &swarm.swarm.id,
        AddSwarmWorkerRequest {
            roster_name: "worker-a".to_string(),
            agent_id: Some("jarvis".to_string()),
            archetype: None,
            role: Some("A".to_string()),
            model: None,
            workspace_mode: Some("worktree".to_string()),
            brief: None,
        },
    )
    .await
    .unwrap();
    let worker_b = add_worker(
        &rt,
        &swarm.swarm.id,
        AddSwarmWorkerRequest {
            roster_name: "worker-b".to_string(),
            agent_id: Some("jarvis".to_string()),
            archetype: None,
            role: Some("B".to_string()),
            model: None,
            workspace_mode: Some("worktree".to_string()),
            brief: None,
        },
    )
    .await
    .unwrap();

    assert_eq!(worker_a.base_commit_sha.as_deref(), Some(initial_sha.as_str()));
    assert_eq!(worker_b.base_commit_sha.as_deref(), Some(initial_sha.as_str()));

    // Main repo status must remain clean (.jarvis-worktrees/ excluded via .git/info/exclude)
    assert!(
        run_git(&repo_dir, &["status", "--porcelain"]).is_empty(),
        ".jarvis-worktrees/ must not pollute git status"
    );

    let wt_a = PathBuf::from(worker_a.worktree_path.as_ref().unwrap());
    let wt_b = PathBuf::from(worker_b.worktree_path.as_ref().unwrap());
    std::fs::write(wt_a.join("a.txt"), "from A\n").unwrap();
    std::fs::write(wt_b.join("b.txt"), "from B\n").unwrap();
    run_git(&wt_b, &["add", "."]);
    run_git(&wt_b, &["commit", "-m", "worker B commit"]);

    // Merge Worker A first (moves main HEAD forward)
    let res_a = merge_worker_worktree(
        &rt,
        &swarm.swarm.id,
        "worker-a",
        MergeSwarmWorktreeRequest {
            commit_message: Some("Merge A".to_string()),
            cleanup_worktree: true,
        },
    )
    .await
    .unwrap();
    assert!(res_a.merged);

    // Worker B's diff must still show ONLY b.txt (not an inverse diff of a.txt)
    let diff_b = get_worker_worktree_diff(&rt, &swarm.swarm.id, "worker-b").unwrap();
    assert!(diff_b.has_changes);
    assert!(diff_b.diff.contains("b.txt"));
    assert!(!diff_b.diff.contains("a.txt"));

    // Dirty main workspace guard: uncommitted edit in main blocks merge cleanly
    std::fs::write(repo_dir.join("dirty.txt"), "uncommitted\n").unwrap();
    let blocked = merge_worker_worktree(
        &rt,
        &swarm.swarm.id,
        "worker-b",
        MergeSwarmWorktreeRequest {
            commit_message: None,
            cleanup_worktree: false,
        },
    )
    .await
    .unwrap();
    assert!(!blocked.merged);
    assert!(blocked.summary.to_ascii_lowercase().contains("commit or stash"));
    std::fs::remove_file(repo_dir.join("dirty.txt")).unwrap();

    // Now Worker B merges cleanly onto main
    let res_b = merge_worker_worktree(
        &rt,
        &swarm.swarm.id,
        "worker-b",
        MergeSwarmWorktreeRequest {
            commit_message: None,
            cleanup_worktree: false,
        },
    )
    .await
    .unwrap();
    assert!(res_b.merged);
    assert!(repo_dir.join("b.txt").is_file());

    // Mark worker-b done and complete swarm -> clean worktree is auto-removed
    db.update_swarm_worker_state(&worker_b.id, Some("done"), Some(None), None, None)
        .unwrap();
    let _ = update_swarm_status(&rt, &swarm.swarm.id, "completed")
        .await
        .unwrap();
    assert!(
        !wt_b.exists(),
        "clean finished worktree should be cleaned up when swarm completes"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn set_worker_model_resume_and_remove_worker_cleanup() {
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use async_trait::async_trait;
    use jarvis_core::{HarnessCapabilities, HarnessToolSummary};
    use std::sync::Mutex;
    use tokio::sync::mpsc;

    struct TrackingHarness {
        deleted_sessions: Arc<Mutex<Vec<String>>>,
        turns_started: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl AgentHarness for TrackingHarness {
        fn name(&self) -> &str { "copilot" }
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
        async fn list_builtin_tools(&self) -> Result<Vec<HarnessToolSummary>> { Ok(Vec::new()) }
        async fn send_turn(
            &self,
            req: HarnessTurnRequest,
            _tx: mpsc::UnboundedSender<HarnessEvent>,
        ) -> Result<HarnessTurnResult> {
            self.turns_started.lock().unwrap().push(req.prompt.clone());
            Ok(HarnessTurnResult {
                session_id: req.session_id,
                content: "@coordinator [done] resumed on new model".to_string(),
                reasoning_text: None,
                already_committed: false,
                tool_executions: Vec::new(),
            })
        }
        async fn respond_permission(&self, _: &str, _: bool, _: &str, _: Option<String>) -> Result<()> { Ok(()) }
        async fn configure_session(&self, _: &str, _: Option<&str>, _: Option<&str>) -> Result<()> { Ok(()) }
        async fn respond_user_input(&self, _: &str, _: String, _: bool, _: bool) -> Result<()> { Ok(()) }
        async fn respond_tool_invocation(&self, _: &str, _: bool, _: String, _: Option<String>) -> Result<()> { Ok(()) }
        async fn cancel_session(&self, _: &str, _: Option<&str>) -> Result<()> { Ok(()) }
        async fn delete_session(&self, sid: &str) -> Result<()> {
            self.deleted_sessions.lock().unwrap().push(sid.to_string());
            Ok(())
        }
    }

    let deleted_sessions = Arc::new(Mutex::new(Vec::new()));
    let turns_started = Arc::new(Mutex::new(Vec::new()));
    let harness = Arc::new(TrackingHarness {
        deleted_sessions: deleted_sessions.clone(),
        turns_started: turns_started.clone(),
    });

    let (dir, db, rt) = make_swarm_test_runtime("model-resume-remove", harness);
    let detail = create_swarm(
        &rt,
        CreateSwarmRequest {
            title: Some("Resume & Remove".to_string()),
            goal: "Test model resume and worker removal".to_string(),
            coordinator_thread_id: None,
            working_directory: Some(dir.to_string_lossy().to_string()),
            workers: Vec::new(),
            auto_start_coordinator: false,
        },
    )
    .await
    .unwrap();

    let worker = add_worker(
        &rt,
        &detail.swarm.id,
        AddSwarmWorkerRequest {
            roster_name: "coder".to_string(),
            agent_id: Some("jarvis".to_string()),
            archetype: None,
            role: Some("Coder".to_string()),
            model: Some("gpt-4.1".to_string()),
            workspace_mode: Some("inherit".to_string()),
            brief: None,
        },
    )
    .await
    .unwrap();

    // Put worker into error state and attach a harness session ID
    db.update_swarm_worker_state(&worker.id, Some("error"), Some(None), None, Some(Some("quota")))
        .unwrap();
    db.set_thread_harness_session_id(&worker.thread_id, Some("sess-worker-1"))
        .unwrap();

    // Hot-swap model with resume=true -> switches model and triggers a turn
    let resumed = set_worker_model(
        &rt,
        &detail.swarm.id,
        "coder",
        "claude-sonnet-4.5",
        Some("quota fallback"),
        true,
    )
    .await
    .unwrap();
    assert_eq!(resumed.model.as_deref(), Some("claude-sonnet-4.5"));

    // Wait briefly for the resumed turn to execute
    for _ in 0..40 {
        if !turns_started.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !turns_started.lock().unwrap().is_empty(),
        "set_worker_model(resume=true) must wake and run the worker"
    );

    // Remove worker -> deletes DB row, thread, and harness session
    let removed = remove_worker(&rt, &detail.swarm.id, "coder", true)
        .await
        .unwrap();
    assert_eq!(removed.id, worker.id);
    assert!(db.get_swarm_worker(&worker.id).unwrap().is_none());
    assert!(db.get_thread(&worker.thread_id).unwrap().is_none());
    assert!(
        deleted_sessions
            .lock()
            .unwrap()
            .iter()
            .any(|s| s == "sess-worker-1"),
        "remove_worker must delete harness session"
    );

    let _ = std::fs::remove_dir_all(&dir);
}



