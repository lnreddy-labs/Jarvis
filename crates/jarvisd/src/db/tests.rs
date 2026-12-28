use super::*;
use jarvis_core::agent::load_agents_from_dir;
    use jarvis_core::JarvisConfig;
    use serde_json::json;
    use std::path::PathBuf;

    fn temp_db_path(label: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("jarvis-test-{label}-{}.db", Uuid::new_v4()));
        p
    }

    #[test]
    fn external_threads_and_crash_recovery_round_trip() {
        let path = temp_db_path("inbox-recovery");
        let db = Database::open(&path).expect("open temp db");

        let thread = db
            .create_thread("jira-autoprep", "[jira] PROJ-101")
            .expect("create thread");
        let run = db
            .create_run("jira-autoprep", &thread.id, "corr-1", "inbox:jira")
            .expect("create run");

        // Single-flight lock sees active running run
        let blocker = db
            .has_active_or_blocked_run_for_agent("jira-autoprep")
            .expect("check blocker");
        assert_eq!(blocker.as_ref().map(|r| r.id.as_str()), Some(run.id.as_str()));

        // External thread upsert + lookup
        let ext = db
            .upsert_external_thread(
                "jira",
                "PROJ-101",
                &thread.id,
                Some(&run.id),
                "jira-autoprep",
                Some("[jira] PROJ-101"),
                &json!({ "priority": "High" }),
            )
            .expect("upsert external thread");
        assert_eq!(ext.external_id, "PROJ-101");

        let fetched = db
            .get_external_thread("jira", "PROJ-101")
            .expect("get external thread")
            .expect("record exists");
        assert_eq!(fetched.thread_id, thread.id);
        assert_eq!(fetched.run_id.as_deref(), Some(run.id.as_str()));

        // Startup crash recovery marks running run as failed and clears single-flight lock
        let recovered = db.recover_orphaned_runs().expect("recover runs");
        assert_eq!(recovered, 1);
        let after = db.get_run(&run.id).expect("get run").expect("run exists");
        assert_eq!(after.status, RunStatus::Failed);
        assert!(db
            .has_active_or_blocked_run_for_agent("jira-autoprep")
            .expect("recheck blocker")
            .is_none());

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn all_shipped_agents_and_example_config_parse_cleanly() {
        let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .expect("workspace root");

        let agents =
            load_agents_from_dir(&workspace_root.join("agents")).expect("load agents directory");
        let ids: Vec<&str> = agents.iter().map(|a| a.meta.id.as_str()).collect();
        assert!(ids.contains(&"jarvis"), "missing jarvis agent");
        assert!(ids.contains(&"prod-file-monitor"), "missing prod-file-monitor agent");
        assert!(ids.contains(&"vuln-triage"), "missing vuln-triage agent");
        assert!(ids.contains(&"jira-autoprep"), "missing jira-autoprep agent");

        let cfg = JarvisConfig::load(&workspace_root.join("jarvis.toml.example"))
            .expect("parse jarvis.toml.example");
        assert!(cfg.notifications.enabled);
        assert!(cfg.scheduler.single_flight_per_agent);
        assert!(cfg.security.redact_secrets_in_logs);
    }

    #[test]
    fn usage_records_and_context_usage_roundtrip_copilot_and_byok() {
        let path = std::env::temp_dir().join(format!("jarvis-usage-test-{}.db", Uuid::new_v4()));
        let db = Database::open(&path).expect("open db");

        let thread = db.create_thread("jarvis", "Usage Test").expect("create thread");
        let run = db
            .create_run("jarvis", &thread.id, "corr-usage-1", "manual")
            .expect("create run");

        // 1. Native Copilot main-agent call with AI credits + premium cost
        db.insert_usage_record(&UsageRecordInput {
            thread_id: thread.id.clone(),
            run_id: run.id.clone(),
            agent_id: "jarvis".to_string(),
            subagent_id: None,
            model: "claude-sonnet-4".to_string(),
            is_byok: false,
            interaction_type: Some("conversation-agent".to_string()),
            initiator: None,
            input_tokens: 4000,
            output_tokens: 1000,
            cache_read_tokens: 2000,
            cache_write_tokens: 500,
            reasoning_tokens: 300,
            premium_cost: Some(1.0),
            nano_aiu: Some(250_000_000.0), // 0.25 AI credits
            ai_credits_status: Some("complete".to_string()),
            duration_ms: Some(1400),
            api_call_id: Some("call-1".to_string()),
        })
        .expect("insert copilot usage");

        // 2. Subagent call on BYOK (no AI credits reported -> should mark summary partial, never fake 0)
        db.upsert_subagent_run(&SubagentRunRecord {
            id: format!("{}::sub-1", run.id),
            subagent_id: "sub-1".to_string(),
            run_id: run.id.clone(),
            thread_id: thread.id.clone(),
            parent_subagent_id: None,
            tool_call_id: Some("tc-sub-1".to_string()),
            name: "explorer".to_string(),
            display_name: "Explorer".to_string(),
            agent_type: Some("explore".to_string()),
            execution_mode: Some("sync".to_string()),
            model: Some("gemini-4-hydrogen".to_string()),
            description: Some("Scan files".to_string()),
            prompt: None,
            status: "completed".to_string(),
            tool_calls: Vec::new(),
            output_text: None,
            reasoning_text: None,
            error: None,
            total_tool_calls: 2,
            total_tokens: None,
            usage: None,
            duration_ms: Some(900),
            started_at: Utc::now(),
            finished_at: Some(Utc::now()),
        })
        .expect("upsert subagent");

        db.insert_usage_record(&UsageRecordInput {
            thread_id: thread.id.clone(),
            run_id: run.id.clone(),
            agent_id: "jarvis".to_string(),
            subagent_id: Some("sub-1".to_string()),
            model: "gemini-4-hydrogen".to_string(),
            is_byok: true,
            interaction_type: Some("conversation-subagent".to_string()),
            initiator: Some("sub-agent".to_string()),
            input_tokens: 2500,
            output_tokens: 500,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 150,
            premium_cost: None,
            nano_aiu: None,
            ai_credits_status: Some("unavailable".to_string()),
            duration_ms: Some(800),
            api_call_id: Some("call-2".to_string()),
        })
        .expect("insert byok subagent usage");

        // 3. Persist context window snapshot
        db.update_thread_context_usage(
            &thread.id,
            &ContextUsageSnapshot {
                current_tokens: 18_500,
                token_limit: 128_000,
                messages_length: 6,
                system_tokens: 1_500.into(),
                conversation_tokens: 15_800.into(),
                tool_definitions_tokens: 1_200.into(),
                updated_at: Some(Utc::now()),
            },
        )
        .expect("update context usage");

        // Verify thread usage rollup
        let tu = db.get_thread_usage(&thread.id).expect("get thread usage");
        assert_eq!(tu.summary.calls, 2);
        assert_eq!(tu.summary.input_tokens, 6500);
        assert_eq!(tu.summary.output_tokens, 1500);
        assert_eq!(tu.summary.total_tokens, 8000);
        assert_eq!(tu.summary.cache_read_tokens, 2000);
        assert_eq!(tu.summary.reasoning_tokens, 450);
        assert_eq!(tu.summary.subagent_calls, 1);
        assert_eq!(tu.summary.subagent_tokens, 3000);
        assert!(tu.summary.has_copilot);
        assert!(tu.summary.has_byok);
        assert!((tu.summary.ai_credits.unwrap() - 0.25).abs() < 1e-6);
        assert_eq!(tu.summary.ai_credits_status.as_deref(), Some("partial"));
        assert!((tu.summary.premium_requests.unwrap() - 1.0).abs() < 1e-6);
        assert_eq!(tu.summary.by_model.len(), 2);
        let ctx = tu.context.expect("context snapshot persisted");
        assert_eq!(ctx.current_tokens, 18_500);
        assert_eq!(ctx.token_limit, 128_000);

        // Verify run & subagent usage hydration
        let fetched_run = db.get_run(&run.id).expect("get run").expect("run exists");
        assert_eq!(fetched_run.usage.as_ref().map(|u| u.total_tokens), Some(8000));

        let subs = db.list_subagent_runs(Some(&thread.id), 10).expect("list subagents");
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].total_tokens, Some(3000));
        let sub_u = subs[0].usage.as_ref().expect("subagent usage attached");
        assert!(sub_u.has_byok);
        assert!(!sub_u.has_copilot);
        assert!(sub_u.ai_credits.is_none());
        assert_eq!(sub_u.ai_credits_status.as_deref(), Some("unavailable"));

        // Verify BYOK-only thread never reports fake 0 credits
        let byok_thread = db.create_thread("jarvis", "BYOK Only").expect("create byok thread");
        let byok_run = db
            .create_run("jarvis", &byok_thread.id, "corr-byok-1", "manual")
            .expect("create byok run");
        db.insert_usage_record(&UsageRecordInput {
            thread_id: byok_thread.id.clone(),
            run_id: byok_run.id.clone(),
            agent_id: "jarvis".to_string(),
            subagent_id: None,
            model: "gemini-4-hydrogen".to_string(),
            is_byok: true,
            interaction_type: None,
            initiator: None,
            input_tokens: 1200,
            output_tokens: 300,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            premium_cost: None,
            nano_aiu: None,
            ai_credits_status: Some("unavailable".to_string()),
            duration_ms: Some(500),
            api_call_id: None,
        })
        .expect("insert byok usage");
        let byok_tu = db.get_thread_usage(&byok_thread.id).expect("get byok usage");
        assert!(byok_tu.summary.ai_credits.is_none());
        assert!(byok_tu.summary.premium_requests.is_none());
        assert_eq!(byok_tu.summary.ai_credits_status.as_deref(), Some("unavailable"));

        // Verify global usage rollup across both threads
        let mut names = HashMap::new();
        names.insert("jarvis".to_string(), "Jarvis".to_string());
        let global = db.get_global_usage("7d", &names).expect("get global usage");
        assert_eq!(global.range, "7d");
        assert_eq!(global.summary.calls, 3);
        assert_eq!(global.summary.total_tokens, 9500);
        assert_eq!(global.runs, 2);
        assert_eq!(global.active_threads, 2);
        assert_eq!(global.by_agent.len(), 1);
        assert_eq!(global.by_agent[0].agent_name, "Jarvis");
        assert_eq!(global.by_agent[0].runs, 2);
        assert_eq!(global.top_threads.len(), 2);
        assert_eq!(global.top_threads[0].thread_id, thread.id);
        assert_eq!(global.by_day.len(), 7);

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn message_reasoning_persists_across_reload() {
        let path = temp_db_path("msg-reasoning");
        let db = Database::open(&path).expect("open db");
        let thread = db.create_thread("jarvis", "Reasoning Test").expect("thread");

        let saved = db
            .append_message_with_reasoning(
                &thread.id,
                "assistant",
                "Here is the complete answer.",
                Some("Step 1: check config.\nStep 2: verify endpoints.".to_string()),
                None,
                None,
            )
            .expect("append assistant message with reasoning");
        assert_eq!(
            saved.reasoning_text.as_deref(),
            Some("Step 1: check config.\nStep 2: verify endpoints.")
        );

        let plain = db
            .append_message(&thread.id, "assistant", "Follow-up without reasoning.", None, None)
            .expect("append plain message");
        assert!(plain.reasoning_text.is_none());

        let reloaded = db.list_messages(&thread.id, 20).expect("list messages");
        assert_eq!(reloaded.len(), 2);
        assert_eq!(
            reloaded[0].reasoning_text.as_deref(),
            Some("Step 1: check config.\nStep 2: verify endpoints.")
        );
        assert_eq!(reloaded[0].content, "Here is the complete answer.");
        assert!(reloaded[1].reasoning_text.is_none());

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn message_attachments_persist_and_hydrate_backwards_compatibly() {
        let path = temp_db_path("msg-attachments");
        let db = Database::open(&path).expect("open db");
        let thread = db
            .create_thread("jarvis", "Attachments Test")
            .expect("thread");

        // Legacy message with no attachments (NULL attachments_json)
        let plain = db
            .append_message(&thread.id, "user", "Plain message", None, None)
            .expect("append plain");
        assert!(plain.attachments.is_empty());

        // Message with structured attachments
        let att = AttachmentRecord {
            id: "att-123".to_string(),
            kind: "file".to_string(),
            name: "quarterly-report.pdf".to_string(),
            mime_type: "application/pdf".to_string(),
            size_bytes: 4096,
            path: Some("D:/Github/Jarvis/data/attachments/t/att-123-quarterly-report.pdf".to_string()),
            url: Some(format!("/api/attachments/{}/att-123", thread.id)),
            data_url: None,
            preview_text: Some("Q4 revenue summary".to_string()),
            line_count: Some(120),
            source: Some("upload".to_string()),
        };
        let saved = db
            .append_message_full(
                &thread.id,
                "user",
                "Please summarize this report.",
                None,
                None,
                None,
                vec![att.clone()],
            )
            .expect("append message with attachment");
        assert_eq!(saved.attachments.len(), 1);
        assert_eq!(saved.attachments[0], att);

        let reloaded = db.list_messages(&thread.id, 20).expect("list messages");
        assert_eq!(reloaded.len(), 2);
        assert!(reloaded[0].attachments.is_empty());
        assert_eq!(reloaded[1].attachments.len(), 1);
        assert_eq!(reloaded[1].attachments[0], att);

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn message_agent_id_persists_and_hydrates() {
        let path = temp_db_path("msg-agent-id");
        let db = Database::open(&path).expect("open db");
        let thread = db.create_thread("jarvis", "Shared Thread").expect("thread");

        let user_msg = db
            .append_message(&thread.id, "user", "@github-reviewer check PR #42", None, None)
            .expect("append user msg");
        assert!(user_msg.agent_id.is_none());

        let assistant_msg = db
            .append_message_with_agent(
                &thread.id,
                "assistant",
                "PR #42 looks solid.",
                Some("github-reviewer".to_string()),
                Some("Checked diff.".to_string()),
                None,
                None,
            )
            .expect("append specialist msg");
        assert_eq!(assistant_msg.agent_id.as_deref(), Some("github-reviewer"));

        let reloaded = db.list_messages(&thread.id, 20).expect("list messages");
        assert_eq!(reloaded.len(), 2);
        assert!(reloaded[0].agent_id.is_none());
        assert_eq!(reloaded[1].agent_id.as_deref(), Some("github-reviewer"));
        assert_eq!(reloaded[1].reasoning_text.as_deref(), Some("Checked diff."));

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn swarm_db_crud_and_atomic_seq_increments() {
        let path = temp_db_path("swarm-crud");
        let db = Database::open(&path).expect("open db");
        let coord_thread = db.create_thread("jarvis", "Coord").expect("coord thread");
        let worker_thread = db.create_thread("jarvis", "Worker 1").expect("worker thread");

        let swarm = db
            .create_swarm(
                "Build Feature X",
                "Implement backend and frontend in parallel",
                Some(&coord_thread.id),
                Some("D:/repo"),
            )
            .expect("create swarm");
        assert_eq!(swarm.status, "active");
        assert_eq!(swarm.coordinator_thread_id.as_deref(), Some(coord_thread.id.as_str()));

        let worker = db
            .add_swarm_worker(
                &swarm.id,
                "backend",
                "jarvis",
                "Backend Engineer",
                Some("gpt-5"),
                "inherit",
                None,
                &worker_thread.id,
            )
            .expect("add worker");
        assert_eq!(worker.roster_name, "backend");
        assert_eq!(worker.status, "waiting");
        assert_eq!(worker.last_seen_seq, 0);

        let updated_worker = db
            .update_swarm_worker_state(
                &worker.id,
                Some("working"),
                Some(Some("run-123")),
                Some(2),
                Some(Some("Implementing API")),
            )
            .expect("update worker")
            .expect("worker exists");
        assert_eq!(updated_worker.status, "working");
        assert_eq!(updated_worker.active_run_id.as_deref(), Some("run-123"));
        assert_eq!(updated_worker.last_seen_seq, 2);
        assert_eq!(updated_worker.last_summary.as_deref(), Some("Implementing API"));

        let m1 = db
            .post_swarm_message(&swarm.id, "user", &[], "Goal: ship Feature X", "brief")
            .expect("post m1");
        let m2 = db
            .post_swarm_message(
                &swarm.id,
                "coordinator",
                &["backend".to_string()],
                "@backend build REST endpoints",
                "brief",
            )
            .expect("post m2");
        let m3 = db
            .post_swarm_message(
                &swarm.id,
                "backend",
                &["coordinator".to_string()],
                "@coordinator [done] REST endpoints landed",
                "done",
            )
            .expect("post m3");
        assert_eq!(m1.seq, 1);
        assert_eq!(m2.seq, 2);
        assert_eq!(m3.seq, 3);
        assert_eq!(m2.mentions, vec!["backend".to_string()]);

        let since_1 = db
            .list_swarm_messages(&swarm.id, Some(1), 50)
            .expect("list since 1");
        assert_eq!(since_1.len(), 2);
        assert_eq!(since_1[0].seq, 2);
        assert_eq!(since_1[1].seq, 3);

        let fetched = db.get_swarm(&swarm.id).expect("get swarm").expect("exists");
        assert_eq!(fetched.workers.len(), 1);
        assert_eq!(fetched.message_count, 3);

        let paused = db
            .update_swarm_status(&swarm.id, "paused")
            .expect("pause swarm")
            .expect("exists");
        assert_eq!(paused.status, "paused");

        let all = db.list_swarms().expect("list swarms");
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].message_count, 3);

        let deleted = db.delete_swarm(&swarm.id).expect("delete swarm");
        assert!(deleted.is_some());
        assert!(db.get_swarm(&swarm.id).expect("get deleted").is_none());
        assert!(db.list_swarm_workers(&swarm.id).expect("list workers").is_empty());
        assert!(db.list_swarm_messages(&swarm.id, None, 50).expect("list msgs").is_empty());

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn swarm_coordinator_seen_seq_thread_lookup_and_active_run_checks() {
        let path = temp_db_path("swarm-coord-helpers");
        let db = Database::open(&path).expect("open db");
        let coord_thread = db.create_thread("jarvis", "Main Thread").expect("coord thread");
        let other_thread = db.create_thread("jarvis", "Other Thread").expect("other thread");

        let s1 = db
            .create_swarm("Swarm 1", "Goal 1", Some(&coord_thread.id), None)
            .expect("create s1");
        let s2 = db
            .create_swarm("Swarm 2", "Goal 2", Some(&coord_thread.id), None)
            .expect("create s2");
        let _s_other = db
            .create_swarm("Other Swarm", "Other Goal", Some(&other_thread.id), None)
            .expect("create s_other");

        // Default seen seq is 0 and persists across updates
        assert_eq!(db.get_swarm_coordinator_seen_seq(&s1.id).unwrap(), 0);
        db.set_swarm_coordinator_seen_seq(&s1.id, 4).unwrap();
        assert_eq!(db.get_swarm_coordinator_seen_seq(&s1.id).unwrap(), 4);

        // Posting a message advances latest seq and bumps s1.updated_at above s2
        let m1 = db
            .post_swarm_message(&s1.id, "user", &[], "Goal 1", "brief")
            .unwrap();
        assert_eq!(db.get_swarm_latest_seq(&s1.id).unwrap(), m1.seq);
        assert_eq!(db.get_swarm_latest_seq(&s2.id).unwrap(), 0);

        // list_swarms_for_coordinator_thread returns only swarms linked to coord_thread ordered by updated_at DESC
        let linked = db
            .list_swarms_for_coordinator_thread(&coord_thread.id)
            .expect("list linked swarms");
        assert_eq!(linked.len(), 2);
        assert_eq!(linked[0].id, s1.id);
        assert_eq!(linked[1].id, s2.id);

        let other_linked = db
            .list_swarms_for_coordinator_thread(&other_thread.id)
            .expect("list other linked");
        assert_eq!(other_linked.len(), 1);

        // has_active_run_for_thread reflects active vs terminal run statuses
        assert!(!db.has_active_run_for_thread(&coord_thread.id).unwrap());
        let run = db
            .create_run("jarvis", &coord_thread.id, "corr-1", "user_reply")
            .expect("create run");
        assert!(db.has_active_run_for_thread(&coord_thread.id).unwrap());
        db.update_run(&run.id, RunStatus::WaitingApproval, 1, None)
            .unwrap();
        assert!(db.has_active_run_for_thread(&coord_thread.id).unwrap());
        db.update_run(&run.id, RunStatus::Completed, 2, None)
            .unwrap();
        assert!(!db.has_active_run_for_thread(&coord_thread.id).unwrap());

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn update_swarm_worker_model_updates_worker_and_thread_model() {
        let path = temp_db_path("swarm-worker-model");
        let db = Database::open(&path).expect("open db");
        let worker_thread = db
            .create_thread("jarvis", "[Swarm] Model Switch · @backend")
            .expect("worker thread");
        let swarm = db
            .create_swarm("Model Switch", "Switch model live", None, None)
            .expect("create swarm");
        let worker = db
            .add_swarm_worker(
                &swarm.id,
                "backend",
                "jarvis",
                "Backend",
                Some("gpt-4.1"),
                "inherit",
                None,
                &worker_thread.id,
            )
            .expect("add worker");

        let updated = db
            .update_swarm_worker_model(&worker.id, "claude-sonnet-4.5")
            .expect("update worker model")
            .expect("worker exists");
        assert_eq!(updated.model.as_deref(), Some("claude-sonnet-4.5"));

        let reloaded_worker = db
            .get_swarm_worker(&worker.id)
            .expect("get worker")
            .expect("worker exists");
        assert_eq!(reloaded_worker.model.as_deref(), Some("claude-sonnet-4.5"));

        let reloaded_thread = db
            .get_thread(&worker_thread.id)
            .expect("get thread")
            .expect("thread exists");
        assert_eq!(reloaded_thread.model.as_deref(), Some("claude-sonnet-4.5"));

        assert!(db
            .update_swarm_worker_model("nonexistent-worker", "gpt-5")
            .expect("update missing")
            .is_none());

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn soft_delete_thread_hides_thread_and_preserves_global_usage() {
        let path = temp_db_path("soft-delete-usage");
        let db = Database::open(&path).expect("open db");

        let active_thread = db
            .create_thread("jarvis", "Keep Me")
            .expect("create active thread");
        let deleted_thread = db
            .create_thread("jarvis", "Delete Me")
            .expect("create deleted thread");
        db.set_thread_harness_session_id(&deleted_thread.id, Some("sess-123"))
            .expect("set session");

        let run_active = db
            .create_run("jarvis", &active_thread.id, "corr-a", "user_reply")
            .expect("create active run");
        let run_deleted = db
            .create_run("jarvis", &deleted_thread.id, "corr-d", "user_reply")
            .expect("create deleted run");

        db.insert_usage_record(&UsageRecordInput {
            thread_id: active_thread.id.clone(),
            run_id: run_active.id.clone(),
            agent_id: "jarvis".to_string(),
            subagent_id: None,
            model: "gpt-5".to_string(),
            is_byok: false,
            interaction_type: None,
            initiator: Some("user".to_string()),
            input_tokens: 1_000,
            output_tokens: 500,
            cache_read_tokens: 200,
            cache_write_tokens: 0,
            reasoning_tokens: 100,
            premium_cost: Some(1.0),
            nano_aiu: Some(500_000_000.0),
            ai_credits_status: Some("ok".to_string()),
            duration_ms: Some(400),
            api_call_id: None,
        })
        .expect("insert active usage");

        db.insert_usage_record(&UsageRecordInput {
            thread_id: deleted_thread.id.clone(),
            run_id: run_deleted.id.clone(),
            agent_id: "jarvis".to_string(),
            subagent_id: None,
            model: "claude-sonnet-4.5".to_string(),
            is_byok: false,
            interaction_type: None,
            initiator: Some("user".to_string()),
            input_tokens: 4_000,
            output_tokens: 2_000,
            cache_read_tokens: 800,
            cache_write_tokens: 0,
            reasoning_tokens: 300,
            premium_cost: Some(2.5),
            nano_aiu: Some(1_500_000_000.0),
            ai_credits_status: Some("ok".to_string()),
            duration_ms: Some(900),
            api_call_id: None,
        })
        .expect("insert deleted usage");

        // Soft-delete returns the pre-delete record (including harness_session_id for cleanup)
        let removed = db
            .delete_thread(&deleted_thread.id)
            .expect("soft delete")
            .expect("thread existed");
        assert_eq!(removed.id, deleted_thread.id);
        assert_eq!(removed.harness_session_id.as_deref(), Some("sess-123"));

        // Second delete is a clean no-op
        assert!(db.delete_thread(&deleted_thread.id).unwrap().is_none());

        // Hidden from get_thread and list_threads
        assert!(db.get_thread(&deleted_thread.id).unwrap().is_none());
        let listed = db.list_threads().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, active_thread.id);

        // Still inspectable via get_thread_any_status with status='deleted' and cleared session
        let raw = db
            .get_thread_any_status(&deleted_thread.id)
            .unwrap()
            .expect("row preserved");
        assert_eq!(raw.status, "deleted");
        assert!(raw.harness_session_id.is_none());

        // Default thread lookup never resurrects a soft-deleted thread
        let _ = db.delete_thread(&active_thread.id).unwrap();
        let fresh_default = db
            .get_or_create_default_thread("jarvis", "New thread")
            .expect("create new default thread");
        assert_ne!(fresh_default.id, active_thread.id);
        assert_ne!(fresh_default.id, deleted_thread.id);

        // Global usage preserves 100% of tokens, premium requests, AI credits, and top_threads
        let mut names = HashMap::new();
        names.insert("jarvis".to_string(), "Jarvis".to_string());
        let usage = db.get_global_usage("all", &names).expect("global usage");
        assert_eq!(usage.summary.calls, 2);
        assert_eq!(usage.summary.input_tokens, 5_000);
        assert_eq!(usage.summary.output_tokens, 2_500);
        assert_eq!(usage.summary.total_tokens, 7_500);
        assert_eq!(usage.summary.cache_read_tokens, 1_000);
        assert_eq!(usage.summary.reasoning_tokens, 400);
        assert_eq!(usage.summary.premium_requests, Some(3.5));
        assert!((usage.summary.ai_credits.unwrap() - 2.0).abs() < 1e-6);
        assert_eq!(usage.top_threads.len(), 2);
        assert_eq!(usage.top_threads[0].thread_id, deleted_thread.id);
        assert_eq!(usage.top_threads[0].title, "Delete Me (deleted)");
        assert_eq!(usage.top_threads[0].total_tokens, 6_000);

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn tasks_crud_filtering_summary_and_reminders() {
        let path = temp_db_path("tasks-engine");
        let db = Database::open(&path).expect("open temp db");

        let past_due = (Utc::now() - ChronoDuration::hours(2)).to_rfc3339();
        let future_due = (Utc::now() + ChronoDuration::hours(6)).to_rfc3339();
        let today_date_only = Local::now().format("%Y-%m-%d").to_string();

        // Bulk creation: RFC3339 overdue, YYYY-MM-DD date-only, future due, and no due date
        let t_overdue = db
            .create_task(&CreateTaskItem {
                title: "Submit quarterly report".to_string(),
                notes: "Send to finance".to_string(),
                priority: Some("urgent".to_string()),
                due_at: Some(past_due),
                remind_at: None,
                project: Some("Finance".to_string()),
                tags: vec!["q4".to_string(), "finance".to_string()],
                notify_teams: Some(true),
                source_thread_id: Some("thread-1".to_string()),
                mission_id: None,
            })
            .expect("create overdue task");
        assert_eq!(t_overdue.status, "todo");
        assert_eq!(t_overdue.priority, "urgent");
        assert!(t_overdue.due_at.is_some());

        let t_date_only = db
            .create_task(&CreateTaskItem {
                title: "Review PR #42".to_string(),
                notes: String::new(),
                priority: Some("high".to_string()),
                due_at: Some(today_date_only),
                remind_at: Some(future_due),
                project: Some("Jarvis".to_string()),
                tags: vec!["code-review".to_string()],
                notify_teams: Some(false),
                source_thread_id: None,
                mission_id: None,
            })
            .expect("create date-only task");
        assert!(t_date_only.due_at.is_some());
        assert!(!t_date_only.notify_teams);

        let t_no_due = db
            .create_task(&CreateTaskItem {
                title: "Clean up backlog".to_string(),
                notes: "Triage old tickets".to_string(),
                priority: Some("low".to_string()),
                due_at: None,
                remind_at: None,
                project: Some("Jarvis".to_string()),
                tags: vec![],
                notify_teams: None,
                source_thread_id: None,
                mission_id: None,
            })
            .expect("create no-due task");
        assert!(t_no_due.due_at.is_none());
        assert!(t_no_due.notify_teams);

        // Filtering & summary
        let (open_tasks, summary) = db
            .list_tasks(&TaskQueryFilter::default())
            .expect("list open tasks");
        assert_eq!(open_tasks.len(), 3);
        assert_eq!(summary.open, 3);
        assert_eq!(summary.no_due_date, 1);
        assert!(summary.overdue >= 1);
        assert_eq!(summary.completed, 0);
        // Overdue / earliest due_at comes first, no-due-date last
        assert_eq!(open_tasks[2].id, t_no_due.id);

        let (overdue_list, _) = db
            .list_tasks(&TaskQueryFilter {
                overdue_only: true,
                ..Default::default()
            })
            .expect("list overdue");
        assert!(overdue_list.iter().any(|t| t.id == t_overdue.id));
        assert!(!overdue_list.iter().any(|t| t.id == t_no_due.id));

        let (no_due_list, _) = db
            .list_tasks(&TaskQueryFilter {
                no_due_date: true,
                ..Default::default()
            })
            .expect("list no due date");
        assert_eq!(no_due_list.len(), 1);
        assert_eq!(no_due_list[0].id, t_no_due.id);

        let (proj_list, _) = db
            .list_tasks(&TaskQueryFilter {
                project: Some("jarvis".to_string()),
                ..Default::default()
            })
            .expect("list by project");
        assert_eq!(proj_list.len(), 2);

        let (search_list, _) = db
            .list_tasks(&TaskQueryFilter {
                search: Some("quarterly".to_string()),
                ..Default::default()
            })
            .expect("list by search");
        assert_eq!(search_list.len(), 1);
        assert_eq!(search_list[0].id, t_overdue.id);

        // Lookup by ID, exact title, and unique substring
        assert_eq!(
            db.find_task_by_id_or_title(&t_overdue.id)
                .unwrap()
                .unwrap()
                .id,
            t_overdue.id
        );
        assert_eq!(
            db.find_task_by_id_or_title("review pr #42")
                .unwrap()
                .unwrap()
                .id,
            t_date_only.id
        );
        assert_eq!(
            db.find_task_by_id_or_title("backlog")
                .unwrap()
                .unwrap()
                .id,
            t_no_due.id
        );

        // Due reminders: t_overdue has due_at <= now and no remind_at, so it's due!
        // t_date_only has remind_at in the future, so NOT due yet!
        let now = Utc::now();
        let due_reminders = db.list_due_task_reminders(now).expect("due reminders");
        assert_eq!(due_reminders.len(), 1);
        assert_eq!(due_reminders[0].id, t_overdue.id);

        // Mark reminded -> no longer returned
        db.mark_task_reminded(&t_overdue.id, now)
            .expect("mark reminded");
        assert!(db.list_due_task_reminders(now).unwrap().is_empty());

        // Snooze resets reminded_at and sets remind_at in the future
        let snoozed = db
            .update_task(
                &t_overdue.id,
                &UpdateTaskRequest {
                    snooze_minutes: Some(30),
                    ..Default::default()
                },
            )
            .expect("snooze")
            .expect("exists");
        assert!(snoozed.reminded_at.is_none());
        assert!(snoozed.remind_at.unwrap() > now);
        assert!(db.list_due_task_reminders(now).unwrap().is_empty());
        assert_eq!(
            db.list_due_task_reminders(now + ChronoDuration::minutes(31))
                .unwrap()
                .len(),
            1
        );

        // Marking done sets completed_at and excludes task from reminders
        let done_task = db
            .update_task(
                &t_overdue.id,
                &UpdateTaskRequest {
                    status: Some("done".to_string()),
                    ..Default::default()
                },
            )
            .expect("mark done")
            .expect("exists");
        assert_eq!(done_task.status, "done");
        assert!(done_task.completed_at.is_some());
        assert!(db
            .list_due_task_reminders(now + ChronoDuration::hours(2))
            .unwrap()
            .is_empty());

        let (_, updated_summary) = db
            .list_tasks(&TaskQueryFilter::default())
            .expect("summary after done");
        assert_eq!(updated_summary.open, 2);
        assert_eq!(updated_summary.completed, 1);

        // Reopening clears completed_at
        let reopened = db
            .update_task(
                &t_overdue.id,
                &UpdateTaskRequest {
                    status: Some("todo".to_string()),
                    ..Default::default()
                },
            )
            .expect("reopen")
            .expect("exists");
        assert!(reopened.completed_at.is_none());

        // Delete
        assert!(db.delete_task(&t_no_due.id).expect("delete"));
        assert!(!db.delete_task(&t_no_due.id).expect("delete twice"));

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn phase2_3_missions_steps_deliverables_idempotency_recovery_and_usage() {
        use crate::db::missions::{
            DeliverableListFilter, MissionListFilter, NewMissionParams, NewMissionStepParams,
        };
        use crate::db::UsageRecordInput;
        use jarvis_core::{
            ArchetypeId, AutonomyTier, CreateMissionDeliverableRequest, DeliverableKind,
            MissionBudget, MissionMode, MissionSource, MissionStatus, MissionStepKind,
            MissionStepStatus, UpdateMissionDeliverableRequest,
        };

        let path = temp_db_path("phase2-missions");
        let db = Database::open(&path).expect("open db");

        // Verify PRAGMA foreign_keys = ON is active
        let fk_on: i64 = db
            .with_writer(|conn| {
                let v: i64 = conn.query_row("PRAGMA foreign_keys;", [], |r| r.get(0))?;
                Ok(v)
            })
            .unwrap();
        assert_eq!(fk_on, 1);

        let coord_thread = db.create_thread("jarvis", "Mission Thread").unwrap();
        let mission = db
            .create_mission(NewMissionParams {
                title: "Audit Auth Flow".to_string(),
                goal: "Inspect auth handlers and report findings".to_string(),
                mode: MissionMode::Swarm,
                status: MissionStatus::Queued,
                source: MissionSource::Manual,
                source_ref: Some("thread-1".to_string()),
                idempotency_key: Some("idem-audit-1".to_string()),
                owner_agent_id: "jarvis".to_string(),
                coordinator_thread_id: Some(coord_thread.id.clone()),
                swarm_id: None,
                working_directory: None,
                model: None,
                autonomy_tier: AutonomyTier::Recommend,
                priority: "normal".to_string(),
                budget: MissionBudget::standard(),
                correlation_id: "corr-m1".to_string(),
                metadata: serde_json::json!({}),
            })
            .expect("create mission");
        assert_eq!(mission.status, MissionStatus::Queued);
        assert_eq!(
            db.find_mission_by_idempotency_key("idem-audit-1")
                .unwrap()
                .unwrap()
                .id,
            mission.id
        );

        // State machine transitions: queued -> running -> paused_budget -> running -> interrupted
        let (prev, running) = db
            .transition_mission_status(&mission.id, MissionStatus::Running, None, None, None, None)
            .expect("queued -> running");
        assert_eq!(prev, MissionStatus::Queued);
        assert_eq!(running.status, MissionStatus::Running);
        assert!(running.started_at.is_some());

        // Invalid transition (running -> queued) must be rejected
        assert!(db
            .transition_mission_status(&mission.id, MissionStatus::Queued, None, None, None, None)
            .is_err());

        // Add step + run + usage + deliverable + event + idempotency record
        let step = db
            .create_mission_step(NewMissionStepParams {
                mission_id: mission.id.clone(),
                step_index: 1,
                step_kind: MissionStepKind::Turn,
                title: "Scan middleware".to_string(),
                agent_id: "vuln-triage".to_string(),
                archetype: Some(ArchetypeId::Sentinel),
                roster_name: None,
                status: MissionStepStatus::Running,
                thread_id: Some(coord_thread.id.clone()),
                run_id: None,
                swarm_worker_id: None,
                model: None,
            })
            .expect("create step");
        assert_eq!(step.archetype, Some(ArchetypeId::Sentinel));

        let run = db
            .create_run_for_mission(
                "jarvis",
                &coord_thread.id,
                Some(&mission.id),
                Some(&step.id),
                "corr-m1",
                "mission",
                false,
                0,
            )
            .expect("create mission run");
        assert_eq!(run.mission_id.as_deref(), Some(mission.id.as_str()));
        assert_eq!(run.mission_step_id.as_deref(), Some(step.id.as_str()));

        db.insert_usage_record(&UsageRecordInput {
            thread_id: coord_thread.id.clone(),
            run_id: run.id.clone(),
            agent_id: "jarvis".to_string(),
            subagent_id: None,
            model: "claude-sonnet-4".to_string(),
            is_byok: false,
            interaction_type: Some("turn".to_string()),
            initiator: Some("mission".to_string()),
            input_tokens: 1_200,
            output_tokens: 300,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            premium_cost: Some(1.0),
            nano_aiu: Some(0.0),
            ai_credits_status: None,
            duration_ms: Some(850),
            api_call_id: None,
        })
        .expect("record usage");

        let usage_snap = db
            .recompute_mission_usage(&mission.id)
            .expect("recompute usage");
        assert_eq!(usage_snap.input_tokens + usage_snap.output_tokens, 1_500);

        let del = db
            .create_mission_deliverable(
                &mission.id,
                &CreateMissionDeliverableRequest {
                    step_id: Some(step.id.clone()),
                    run_id: Some(run.id.clone()),
                    thread_id: Some(coord_thread.id.clone()),
                    agent_id: Some("jarvis".to_string()),
                    kind: DeliverableKind::MarkdownReport,
                    title: "Auth Audit Report".to_string(),
                    summary: Some("No critical issues found".to_string()),
                    content: Some("# Report\nAll clear.".to_string()),
                    file_path: None,
                    uri: None,
                    mime_type: Some("text/markdown".to_string()),
                    status: None,
                    metadata: serde_json::json!({ "severity": "low" }),
                },
            )
            .expect("create deliverable");
        let updated_del = db
            .update_mission_deliverable(
                &del.id,
                &UpdateMissionDeliverableRequest {
                    title: Some("Auth Audit Report v2".to_string()),
                    ..Default::default()
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(updated_del.title, "Auth Audit Report v2");
        assert_eq!(
            db.list_mission_deliverables(&DeliverableListFilter {
                mission_id: Some(mission.id.clone()),
                ..Default::default()
            })
            .unwrap()
            .len(),
            1
        );

        let ev = db
            .append_mission_event(
                &mission.id,
                "mission_progress",
                "jarvis",
                Some(MissionStatus::Queued),
                Some(MissionStatus::Running),
                Some(&run.id),
                Some(&step.id),
                "Step 1 active",
                serde_json::json!({ "ok": true }),
            )
            .expect("append mission event");
        assert_eq!(
            db.list_mission_events(&mission.id, None, 50).unwrap()[0].id,
            ev.id
        );

        // Idempotency store round-trip
        db.upsert_idempotency_record(
            "idem-k1",
            "trigger:daily",
            "mission",
            &mission.id,
            None,
            None,
            3600,
        )
        .expect("upsert idempotency");
        let rec = db
            .get_idempotency_record("idem-k1")
            .unwrap()
            .expect("idempotency exists");
        assert_eq!(rec.resource_id, mission.id);

        // Pause for budget and verify GlobalUsageResponse.by_mission includes budget_paused_count & last_used_at
        let (_, paused) = db
            .transition_mission_status(
                &mission.id,
                MissionStatus::PausedBudget,
                Some(Some("token limit")),
                None,
                None,
                None,
            )
            .expect("running -> paused_budget");
        assert_eq!(paused.status, MissionStatus::PausedBudget);

        let global_usage = db
            .get_global_usage("7d", &std::collections::HashMap::new())
            .expect("global usage");
        assert_eq!(global_usage.by_mission.len(), 1);
        let m_usage = &global_usage.by_mission[0];
        assert_eq!(m_usage.mission_id, mission.id);
        assert_eq!(m_usage.total_tokens, 1_500);
        assert_eq!(m_usage.budget_paused_count, 1);
        assert!(m_usage.last_used_at <= Utc::now());

        // Resume then verify boot recovery marks Running mission + run as Interrupted
        db.transition_mission_status(&mission.id, MissionStatus::Running, None, None, None, None)
            .expect("paused_budget -> running");
        let report = db
            .recover_interrupted_execution_state()
            .expect("boot recovery");
        assert_eq!(report.recovered_missions.len(), 1);
        assert_eq!(report.recovered_runs, 1);
        assert_eq!(
            db.get_mission(&mission.id).unwrap().unwrap().status,
            MissionStatus::Interrupted
        );

        let listed = db
            .list_missions(&MissionListFilter {
                status: Some(MissionStatus::Interrupted),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(listed.len(), 1);

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn legacy_swarms_backfill_is_idempotent_and_preserves_casual_chat_and_tasks() {
        use jarvis_core::CreateTaskItem;

        let path = temp_db_path("legacy-backfill");
        let db = Database::open(&path).expect("open db");

        // 1. Seed a casual chat thread and a standalone task — neither should get a mission_id
        let casual_thread = db.create_thread("jarvis", "Casual Chat").unwrap();
        let standalone_task = db
            .create_task(&CreateTaskItem {
                title: "Buy groceries".to_string(),
                notes: String::new(),
                priority: Some("low".to_string()),
                due_at: None,
                remind_at: None,
                project: None,
                tags: vec![],
                notify_teams: None,
                source_thread_id: Some(casual_thread.id.clone()),
                mission_id: None,
            })
            .unwrap();

        // 2. Seed a legacy swarm (with mission_id = NULL) + worker + worker thread + run
        let coord_thread = db.create_thread("jarvis", "Legacy Swarm Coord").unwrap();
        let swarm = db
            .create_swarm(
                "Legacy Refactor Swarm",
                "Refactor modules cleanly",
                Some(&coord_thread.id),
                None,
            )
            .unwrap();
        let worker_thread = db.create_thread("jarvis", "Worker Thread").unwrap();
        let worker = db
            .add_swarm_worker(
                &swarm.id,
                "backend",
                "jarvis",
                "Implement backend module",
                None,
                "inherit",
                None,
                &worker_thread.id,
            )
            .unwrap();
        let _worker_run = db
            .create_run("jarvis", &worker_thread.id, "corr-w", "swarm")
            .unwrap();
        db.update_swarm_worker_state(&worker.id, Some("done"), None, None, None)
            .unwrap();
        db.update_swarm_status(&swarm.id, "completed").unwrap();

        // 3. Run backfill via migrations helper directly
        let backfilled_first = db
            .with_writer(|conn| crate::db::migrations::backfill_legacy_swarms_to_missions(conn))
            .unwrap();
        assert_eq!(backfilled_first, 1);

        // Verify swarm, threads, runs, and steps were linked to the new mission
        let mapped_mission = db
            .get_mission_by_swarm_id(&swarm.id)
            .unwrap()
            .expect("swarm mapped to mission");
        assert_eq!(mapped_mission.title, "Legacy Refactor Swarm");
        assert_eq!(mapped_mission.status, jarvis_core::MissionStatus::Completed);
        assert_eq!(db.list_mission_steps(&mapped_mission.id).unwrap().len(), 1);
        assert_eq!(
            db.get_thread(&coord_thread.id).unwrap().unwrap().mission_id.as_deref(),
            Some(mapped_mission.id.as_str())
        );
        assert_eq!(
            db.get_thread(&worker_thread.id).unwrap().unwrap().mission_id.as_deref(),
            Some(mapped_mission.id.as_str())
        );
        assert_eq!(db.list_runs_for_mission(&mapped_mission.id).unwrap().len(), 1);

        // Verify casual chat thread and standalone task remain UNTOUCHED (mission_id == None)
        assert!(db.get_thread(&casual_thread.id).unwrap().unwrap().mission_id.is_none());
        let fetched_task = db.get_task(&standalone_task.id).unwrap().unwrap();
        assert!(fetched_task.mission_id.is_none());

        // 4. Second run must be a strict no-op (idempotent)
        let backfilled_second = db
            .with_writer(|conn| crate::db::migrations::backfill_legacy_swarms_to_missions(conn))
            .unwrap();
        assert_eq!(backfilled_second, 0);

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn standing_rules_crud_and_match_tracking() {
        use jarvis_core::{
            ActionCategory, CreateStandingRuleRequest, RiskLevel, UpdateStandingRuleRequest,
        };

        let path = temp_db_path("standing-rules");
        let db = Database::open(&path).expect("open db");

        let rule = db
            .create_standing_rule(&CreateStandingRuleRequest {
                agent_id: Some("engineer-bot".to_string()),
                tool_pattern: "shell:*".to_string(),
                category: Some(ActionCategory::ShellExec),
                resource_pattern: Some("cargo test*".to_string()),
                max_risk: RiskLevel::Medium,
                enabled: true,
                note: Some("Safe unit test runs".to_string()),
                ttl_hours: None,
                expires_at: None,
            })
            .expect("create standing rule");
        assert_eq!(rule.match_count, 0);
        assert!(rule.enabled);

        let all_for_agent = db
            .list_standing_rules(Some("engineer-bot"), true)
            .expect("list rules");
        assert_eq!(all_for_agent.len(), 1);

        // Record match increments match_count and updates last_matched_at
        db.record_standing_rule_match(&rule.id)
            .expect("record match");
        let fetched = db.get_standing_rule(&rule.id).unwrap().unwrap();
        assert_eq!(fetched.match_count, 1);
        assert!(fetched.last_matched_at.is_some());

        // Update rule (disable + update note)
        let updated = db
            .update_standing_rule(
                &rule.id,
                &UpdateStandingRuleRequest {
                    enabled: Some(false),
                    note: Some("Paused rule".to_string()),
                    ..Default::default()
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(updated.note.as_deref(), Some("Paused rule"));
        assert!(!updated.enabled);
        assert!(db
            .list_standing_rules(Some("engineer-bot"), true)
            .unwrap()
            .is_empty());
        assert_eq!(
            db.list_standing_rules(Some("engineer-bot"), false)
                .unwrap()
                .len(),
            1
        );

        assert!(db.delete_standing_rule(&rule.id).unwrap());
        assert!(!db.delete_standing_rule(&rule.id).unwrap());

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn fresh_db_records_schema_migrations_v1_and_v2() {
        let path = temp_db_path("migrations-fresh");
        let db = Database::open(&path).expect("open fresh db");

        let recorded: Vec<(i64, String, String)> = db
            .with_reader(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT version, name, applied_at
                     FROM schema_migrations
                     ORDER BY version ASC",
                )?;
                let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(r?);
                }
                Ok(out)
            })
            .expect("query schema_migrations");

        assert_eq!(recorded.len(), 6);
        assert_eq!(recorded[0].0, 1);
        assert_eq!(recorded[0].1, "001_initial_schema");
        assert!(
            DateTime::parse_from_rfc3339(&recorded[0].2).is_ok(),
            "v1 applied_at should be valid RFC3339: {}",
            recorded[0].2
        );
        assert_eq!(recorded[1].0, 2);
        assert_eq!(recorded[1].1, "002_additive_baseline");
        assert!(
            DateTime::parse_from_rfc3339(&recorded[1].2).is_ok(),
            "v2 applied_at should be valid RFC3339: {}",
            recorded[1].2
        );
        assert_eq!(recorded[2].0, 3);
        assert_eq!(recorded[2].1, "003_events_monotonic_seq");
        assert!(
            DateTime::parse_from_rfc3339(&recorded[2].2).is_ok(),
            "v3 applied_at should be valid RFC3339: {}",
            recorded[2].2
        );
        assert_eq!(recorded[3].0, 4);
        assert_eq!(recorded[3].1, "004_event_consumer_cursors");
        assert!(
            DateTime::parse_from_rfc3339(&recorded[3].2).is_ok(),
            "v4 applied_at should be valid RFC3339: {}",
            recorded[3].2
        );
        assert_eq!(recorded[4].0, 5);
        assert_eq!(recorded[4].1, "005_continuity_entity_zone_and_signals");
        assert!(
            DateTime::parse_from_rfc3339(&recorded[4].2).is_ok(),
            "v5 applied_at should be valid RFC3339: {}",
            recorded[4].2
        );
        assert_eq!(recorded[5].0, 6);
        assert_eq!(recorded[5].1, "006_swarm_worker_base_commit_sha");
        assert!(
            DateTime::parse_from_rfc3339(&recorded[5].2).is_ok(),
            "v6 applied_at should be valid RFC3339: {}",
            recorded[5].2
        );

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn reopening_db_skips_applied_migrations_and_preserves_timestamps() {
        let path = temp_db_path("migrations-reopen");
        let db = Database::open(&path).expect("open db first time");

        let read_migrations = |db: &Database| -> Vec<(i64, String, String)> {
            db.with_reader(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT version, name, applied_at
                     FROM schema_migrations
                     ORDER BY version ASC",
                )?;
                let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(r?);
                }
                Ok(out)
            })
            .expect("read schema_migrations")
        };

        let first = read_migrations(&db);
        assert_eq!(first.len(), 6);
        drop(db);

        std::thread::sleep(std::time::Duration::from_millis(15));

        let reopened = Database::open(&path).expect("reopen db");
        let second = read_migrations(&reopened);
        assert_eq!(
            second, first,
            "reopening an already-migrated DB must skip recorded migrations and preserve applied_at"
        );

        drop(reopened);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn legacy_db_without_schema_migrations_adopts_cleanly() {
        // Case 1: Existing pre-versioning DB that already has v1 + additive schema but no schema_migrations table
        let full_legacy_path = temp_db_path("migrations-legacy-full");
        {
            let db = Database::open(&full_legacy_path).expect("seed legacy db");
            db.create_thread("jarvis", "Pre-upgrade Thread")
                .expect("seed thread");
            db.upsert_memory_record("global", "legacy_key", "legacy_val")
                .expect("seed memory");
            db.with_writer(|conn| {
                conn.execute_batch("DROP TABLE schema_migrations;")?;
                Ok(())
            })
            .expect("drop schema_migrations to simulate legacy db");
        }

        let upgraded = Database::open(&full_legacy_path).expect("open legacy full db");
        let versions: Vec<(i64, String)> = upgraded
            .with_reader(|conn| {
                let mut stmt = conn
                    .prepare("SELECT version, name FROM schema_migrations ORDER BY version ASC")?;
                let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(r?);
                }
                Ok(out)
            })
            .expect("query schema_migrations after upgrade");
        assert_eq!(
            versions,
            vec![
                (1, "001_initial_schema".to_string()),
                (2, "002_additive_baseline".to_string()),
                (3, "003_events_monotonic_seq".to_string()),
                (4, "004_event_consumer_cursors".to_string()),
                (5, "005_continuity_entity_zone_and_signals".to_string()),
                (6, "006_swarm_worker_base_commit_sha".to_string()),
            ]
        );
        let threads = upgraded.list_threads().expect("list preserved threads");
        assert!(threads.iter().any(|t| t.title == "Pre-upgrade Thread"));
        let memories = upgraded
            .list_all_memories(10)
            .expect("list preserved memories");
        assert!(memories
            .iter()
            .any(|m| m.key == "legacy_key" && m.value == "legacy_val"));
        drop(upgraded);
        let _ = fs::remove_file(&full_legacy_path);
        let _ = fs::remove_file(format!("{}-wal", full_legacy_path.display()));
        let _ = fs::remove_file(format!("{}-shm", full_legacy_path.display()));

        // Case 2: Minimal v1-only legacy DB (only 001_initial.sql applied, no additive columns or schema_migrations)
        let v1_legacy_path = temp_db_path("migrations-legacy-v1");
        {
            let conn = Connection::open(&v1_legacy_path).expect("open raw v1 sqlite db");
            conn.execute_batch(include_str!("migrations/001_initial.sql"))
                .expect("apply raw 001_initial.sql");
            let now = Utc::now().to_rfc3339();
            conn.execute(
                "INSERT INTO threads (id, agent_id, title, status, created_at, updated_at)
                 VALUES (?1, 'jarvis', 'Minimal V1 Thread', 'active', ?2, ?2)",
                rusqlite::params!["legacy-v1-thread", now],
            )
            .expect("insert v1 thread");
            // Seed legacy v1 events (no `seq` column yet) to verify v3 backfill
            conn.execute(
                "INSERT INTO events (id, topic, kind, correlation_id, hop_count, payload_json, created_at)
                 VALUES ('legacy-ev-1', 'legacy.first', 'custom_topic', 'corr-1', 0, '{}', ?1)",
                rusqlite::params![now],
            )
            .expect("insert first legacy event");
            conn.execute(
                "INSERT INTO events (id, topic, kind, correlation_id, hop_count, payload_json, created_at)
                 VALUES ('legacy-ev-2', 'legacy.second', 'custom_topic', 'corr-2', 0, '{}', ?1)",
                rusqlite::params![now],
            )
            .expect("insert second legacy event");
        }

        let upgraded_v1 = Database::open(&v1_legacy_path).expect("open legacy v1 db");
        let v1_versions: Vec<i64> = upgraded_v1
            .with_reader(|conn| {
                let mut stmt =
                    conn.prepare("SELECT version FROM schema_migrations ORDER BY version ASC")?;
                let rows = stmt.query_map([], |r| r.get(0))?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(r?);
                }
                Ok(out)
            })
            .expect("query schema_migrations on upgraded v1 db");
        assert_eq!(v1_versions, vec![1, 2, 3, 4, 5, 6]);

        // Verify v3 migration backfilled `events.seq` monotonically from `rowid` and next insert continues cleanly
        let backfilled = upgraded_v1
            .list_events_after_seq(0, 10)
            .expect("list backfilled events");
        let backfilled_summary: Vec<(&str, Option<i64>)> = backfilled
            .iter()
            .map(|e| (e.id.as_str(), e.seq))
            .collect();
        assert_eq!(
            backfilled_summary,
            vec![("legacy-ev-1", Some(1)), ("legacy-ev-2", Some(2))]
        );
        assert_eq!(upgraded_v1.latest_event_seq().expect("latest seq"), 2);
        let next_seq = upgraded_v1
            .insert_event(&BusEvent::new(
                "post.upgrade",
                EventKind::CustomTopic,
                None,
                None,
                None,
                CorrelationContext::root(),
                serde_json::json!({}),
            ))
            .expect("insert post-upgrade event");
        assert_eq!(next_seq, 3);

        let preserved = upgraded_v1
            .get_thread("legacy-v1-thread")
            .expect("fetch migrated v1 thread")
            .expect("v1 thread still exists");
        assert_eq!(preserved.title, "Minimal V1 Thread");
        assert_eq!(preserved.harness, "copilot");

        drop(upgraded_v1);
        let _ = fs::remove_file(&v1_legacy_path);
        let _ = fs::remove_file(format!("{}-wal", v1_legacy_path.display()));
        let _ = fs::remove_file(format!("{}-shm", v1_legacy_path.display()));
    }

    #[test]
    fn failing_migration_rolls_back_atomically() {
        use crate::db::migrations::{run_migrations_with, Migration};

        let path = temp_db_path("migrations-rollback");
        let conn = Connection::open(&path).expect("open raw sqlite db");

        fn ok_v1(conn: &Connection) -> Result<()> {
            conn.execute_batch("CREATE TABLE mig_ok (id INTEGER PRIMARY KEY);")?;
            Ok(())
        }

        fn failing_v2(conn: &Connection) -> Result<()> {
            conn.execute_batch(
                "CREATE TABLE mig_partial (id INTEGER PRIMARY KEY);
                 INSERT INTO mig_partial (id) VALUES (1);",
            )?;
            anyhow::bail!("simulated migration failure midway through v2")
        }

        let migrations = [
            Migration {
                version: 1,
                name: "001_ok",
                apply: ok_v1,
            },
            Migration {
                version: 2,
                name: "002_fail",
                apply: failing_v2,
            },
        ];

        let err = run_migrations_with(&conn, &migrations)
            .expect_err("failing v2 migration must return an error");
        assert!(
            err.to_string().contains("002_fail"),
            "unexpected error: {err}"
        );

        // v1 committed cleanly
        let mig_ok_exists: i64 = conn
            .query_row(
                "SELECT COUNT(1) FROM sqlite_master WHERE type = 'table' AND name = 'mig_ok'",
                [],
                |r| r.get(0),
            )
            .expect("check mig_ok");
        assert_eq!(mig_ok_exists, 1);

        // v2 DDL + DML + schema_migrations entry were all rolled back atomically
        let mig_partial_exists: i64 = conn
            .query_row(
                "SELECT COUNT(1) FROM sqlite_master WHERE type = 'table' AND name = 'mig_partial'",
                [],
                |r| r.get(0),
            )
            .expect("check mig_partial");
        assert_eq!(
            mig_partial_exists, 0,
            "partial table from failed migration must be rolled back"
        );

        let recorded_versions: Vec<i64> = {
            let mut stmt = conn
                .prepare("SELECT version FROM schema_migrations ORDER BY version ASC")
                .expect("prepare");
            stmt.query_map([], |r| r.get(0))
                .expect("query")
                .collect::<std::result::Result<Vec<_>, _>>()
                .expect("collect")
        };
        assert_eq!(recorded_versions, vec![1]);

        drop(conn);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn event_consumer_cursors_and_prune_old_events_preserve_unread_rows() {
        let path = temp_db_path("events-prune-cursors");
        let db = Database::open(&path).expect("open db");

        assert_eq!(db.min_event_consumer_cursor().unwrap(), None);
        assert_eq!(db.get_event_consumer_cursor("notif").unwrap(), None);

        // Seed 6 old events (60 days ago) and 2 recent events (now)
        let old_ts = Utc::now() - ChronoDuration::days(60);
        let recent_ts = Utc::now();
        for i in 1..=8 {
            let mut ev = BusEvent::new(
                format!("prune.ev.{i}"),
                EventKind::CustomTopic,
                None,
                None,
                None,
                CorrelationContext::root(),
                json!({ "idx": i }),
            );
            ev.created_at = if i <= 6 { old_ts } else { recent_ts };
            let seq = db.insert_event(&ev).expect("insert event");
            assert_eq!(seq, i);
        }

        // Two consumers: slow consumer at seq 2, fast consumer at seq 5 -> min cursor = 2
        db.upsert_event_consumer_cursor("slow_consumer", 2).unwrap();
        db.upsert_event_consumer_cursor("fast_consumer", 5).unwrap();
        // Attempting to regress a cursor backward keeps the higher watermark
        db.upsert_event_consumer_cursor("fast_consumer", 3).unwrap();
        assert_eq!(db.get_event_consumer_cursor("fast_consumer").unwrap(), Some(5));
        assert_eq!(db.min_event_consumer_cursor().unwrap(), Some(2));

        // Prune events older than 30 days and cap to max 2 rows:
        // rows 1..=2 are <= min_cursor (2) and old, so they get deleted;
        // rows 3..=6 are old AND exceed max_rows=2, yet MUST be preserved because seq > 2!
        let deleted = db.prune_old_events(30, 2).expect("prune with cursors");
        assert_eq!(deleted, 2);

        let remaining_seqs: Vec<i64> = db
            .list_events_after_seq(0, 20)
            .unwrap()
            .into_iter()
            .filter_map(|e| e.seq)
            .collect();
        assert_eq!(remaining_seqs, vec![3, 4, 5, 6, 7, 8]);

        // Advance slow consumer to 5 -> min_cursor becomes 5, now rows 3..=5 can be pruned
        db.upsert_event_consumer_cursor("slow_consumer", 5).unwrap();
        assert_eq!(db.min_event_consumer_cursor().unwrap(), Some(5));
        let deleted_second = db.prune_old_events(30, 2).expect("prune after cursor advance");
        assert_eq!(deleted_second, 3);

        let remaining_after: Vec<i64> = db
            .list_events_after_seq(0, 20)
            .unwrap()
            .into_iter()
            .filter_map(|e| e.seq)
            .collect();
        assert_eq!(remaining_after, vec![6, 7, 8]);

        // Advance both cursors to 8 and prune with max_rows=2 -> seq 6 deleted, 7 & 8 kept
        db.upsert_event_consumer_cursor("slow_consumer", 8).unwrap();
        db.upsert_event_consumer_cursor("fast_consumer", 8).unwrap();
        let deleted_third = db.prune_old_events(30, 2).expect("prune old seq 6");
        assert_eq!(deleted_third, 1);
        let remaining_final: Vec<i64> = db
            .list_events_after_seq(0, 20)
            .unwrap()
            .into_iter()
            .filter_map(|e| e.seq)
            .collect();
        assert_eq!(remaining_final, vec![7, 8]);

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn list_events_by_correlation_returns_ordered_chain() {
        let path = temp_db_path("events-by-correlation");
        let db = Database::open(&path).expect("open db");

        let corr_a = CorrelationContext {
            correlation_id: "corr-alpha".to_string(),
            hop_count: 0,
            causation_event_id: None,
        };
        let corr_b = CorrelationContext {
            correlation_id: "corr-beta".to_string(),
            hop_count: 0,
            causation_event_id: None,
        };

        let t0 = Utc::now();
        let specs = [
            ("a.1", &corr_a, t0),
            ("b.1", &corr_b, t0),
            ("a.2", &corr_a, t0 - ChronoDuration::seconds(120)), // backdated clock skew
            ("a.3", &corr_a, t0),
        ];
        for (topic, corr, ts) in specs {
            let mut ev = BusEvent::new(
                topic,
                EventKind::CustomTopic,
                None,
                None,
                None,
                corr.clone(),
                json!({}),
            );
            ev.created_at = ts;
            db.insert_event(&ev).expect("insert event");
        }

        let chain_a = db
            .list_events_by_correlation("corr-alpha", 10)
            .expect("query corr-alpha");
        let topics_a: Vec<&str> = chain_a.iter().map(|e| e.topic.as_str()).collect();
        assert_eq!(topics_a, vec!["a.1", "a.2", "a.3"]);

        let limited_a = db
            .list_events_by_correlation("corr-alpha", 2)
            .expect("query limited corr-alpha");
        assert_eq!(limited_a.len(), 2);
        assert_eq!(limited_a[0].topic, "a.1");
        assert_eq!(limited_a[1].topic, "a.2");

        let chain_b = db
            .list_events_by_correlation("corr-beta", 10)
            .expect("query corr-beta");
        assert_eq!(chain_b.len(), 1);
        assert_eq!(chain_b[0].topic, "b.1");

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }
