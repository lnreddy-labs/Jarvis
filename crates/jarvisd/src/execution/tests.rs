use crate::bus::EventBus;
use crate::db::Database;
use crate::execution::{
    dedupe_repeated_reasoning, merge_reasoning_text, parse_leading_agent_mention,
    parse_swarm_slash_command, record_committed_reasoning_sections,
    strip_committed_reasoning_sections,
};
use crate::harness::{
    AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult,
};
use crate::mcp_store::McpStore;
use crate::state::{AgentRuntime, CancelReason};
use crate::wiki::KnowledgeBase;
use anyhow::Result;
use async_trait::async_trait;
use jarvis_core::{
    AgentDefinition, AgentFrontmatter, AgentPermissions, CorrelationContext, HarnessCapabilities,
    HarnessToolSummary, JarvisConfig, MessageRecord,
};
use serde_json::json;
use std::sync::Arc;
use tokio::sync::{mpsc, watch};

    struct DummyHarness;

    #[async_trait]
    impl AgentHarness for DummyHarness {
        fn name(&self) -> &str {
            "dummy"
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

    #[test]
    fn parse_leading_agent_mention_matches_loaded_agents_and_ignores_paths() {
        let agents = vec![
            "jarvis".to_string(),
            "github-reviewer".to_string(),
            "vuln-triage".to_string(),
        ];

        assert_eq!(
            parse_leading_agent_mention("@github-reviewer check PR #42", &agents),
            Some(("github-reviewer".to_string(), "check PR #42"))
        );
        assert_eq!(
            parse_leading_agent_mention("  @GITHUB-REVIEWER: inspect diff", &agents),
            Some(("github-reviewer".to_string(), "inspect diff"))
        );
        assert_eq!(
            parse_leading_agent_mention("@vuln-triage", &agents),
            Some(("vuln-triage".to_string(), ""))
        );
        // Must NOT mistake file paths or unknown tokens for agents
        assert_eq!(
            parse_leading_agent_mention("@github-reviewer/README.md check this", &agents),
            None
        );
        assert_eq!(
            parse_leading_agent_mention("@jarvis.toml check config", &agents),
            None
        );
        assert_eq!(
            parse_leading_agent_mention("@unknown-agent hello", &agents),
            None
        );
    }

    #[test]
    fn dedupe_repeated_reasoning_collapses_exact_back_to_back_and_preserves_normal_text() {
        let single = "**Checking tool status and updates**\n\nI need to call for an update on the status and post that it's done.";
        let glued = format!("{single}{single}");
        assert_eq!(dedupe_repeated_reasoning(&glued), single);

        let spaced = format!("{single}\n\n{single}");
        assert_eq!(dedupe_repeated_reasoning(&spaced), single);

        // Multi-step prefix followed by glued duplicate (what old halving missed!)
        let prefix = "**Planning**\n\nLet me inspect the active workers first.";
        let prefixed_glued = format!("{prefix}\n\n{single}{single}");
        assert_eq!(
            dedupe_repeated_reasoning(&prefixed_glued),
            format!("{prefix}\n\n{single}")
        );

        // Multi-paragraph cycle [P1, P2, P1, P2] after a prefix
        let prefixed_spaced = format!("{prefix}\n\n{single}\n\n{single}");
        assert_eq!(
            dedupe_repeated_reasoning(&prefixed_spaced),
            format!("{prefix}\n\n{single}")
        );

        // Whitespace / CRLF differences between copies
        let crlf_dup = format!("{}\r\n\r\n{}", single, single.replace('\n', "\r\n"));
        assert_eq!(dedupe_repeated_reasoning(&crlf_dup), single);

        let normal = "**Checking**\n\nI need to call the tool.\n\n**Summarizing**\n\nNow I will summarize the findings.";
        assert_eq!(dedupe_repeated_reasoning(normal), normal);

        // merge_reasoning_text trusts explicit authoritative reasoning without concatenating buffered
        assert_eq!(
            merge_reasoning_text(&glued, Some(single)),
            Some(single.to_string())
        );
        assert_eq!(
            merge_reasoning_text("Earlier buffered draft that is longer than explicit", Some("Final clean thought")),
            Some("Final clean thought".to_string())
        );

        // Cross-step turn deduplication (pre-tool thought must never repeat on post-tool message)
        let mut committed = std::collections::HashSet::new();
        let step1 = "**Planning worker launch**\n\nI need to launch two workers with a minute delay.";
        record_committed_reasoning_sections(step1, &mut committed);
        assert_eq!(strip_committed_reasoning_sections(step1, &committed), "");
        let step2_with_leak = format!("{step1}\n\n**Summarizing results**\n\nAll files created.");
        assert_eq!(
            strip_committed_reasoning_sections(&step2_with_leak, &committed),
            "**Summarizing results**\n\nAll files created."
        );
    }

    #[test]
    fn parse_swarm_slash_command_parses_goal_cleanly() {
        assert_eq!(
            parse_swarm_slash_command("/swarm Build auth and tests"),
            Some("Build auth and tests".to_string())
        );
        assert_eq!(
            parse_swarm_slash_command("  /SWARM\nShip v2  "),
            Some("Ship v2".to_string())
        );
        assert_eq!(parse_swarm_slash_command("/swarm"), None);
        assert_eq!(parse_swarm_slash_command("/swarm   "), None);
        assert_eq!(parse_swarm_slash_command("/swarming hello"), None);
    }

    #[tokio::test]
    async fn build_custom_agents_for_session_maps_enabled_specialists() {
        let dir = std::env::temp_dir().join(format!("jarvis-custom-agents-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 4));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("kb")).unwrap());
        let harness: Arc<dyn AgentHarness> = Arc::new(DummyHarness);

        let make_agent = |id: &str, name: &str, enabled: bool, model: Option<&str>| AgentDefinition {
            meta: AgentFrontmatter {
                id: id.to_string(),
                name: name.to_string(),
                version: "1.0.0".to_string(),
                description: format!("Desc for {id}"),
                enabled,
                provider: None,
                model: model.map(|s| s.to_string()),
                working_directory: None,
                permission_mode: None,
                agent_mode: None,
                fresh_thread_per_run: Some(true),
                max_steps: 10,
                triggers: Vec::new(),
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
            instructions: format!("Instructions for {id}"),
            source_path: dir.join(format!("{id}/AGENT.md")),
        };

        let rt = AgentRuntime::new(
            JarvisConfig::default(),
            db,
            bus,
            harness,
            mcp_store,
            kb,
            vec![
                make_agent("jarvis", "Jarvis", true, None),
                make_agent("github-reviewer", "PR Reviewer", true, Some("claude-sonnet-4.5")),
                make_agent("disabled-bot", "Disabled Bot", false, None),
                make_agent("alpha-helper", "Alpha Helper", true, None),
            ],
        );

        let custom = rt.build_custom_agents_for_session().await;
        assert_eq!(custom.len(), 2);
        // Sorted deterministically by agent ID
        assert_eq!(custom[0].name, "alpha-helper");
        assert_eq!(custom[0].display_name.as_deref(), Some("Alpha Helper"));
        assert!(custom[0].infer);
        assert_eq!(custom[1].name, "github-reviewer");
        assert_eq!(custom[1].model.as_deref(), Some("claude-sonnet-4.5"));
        assert_eq!(custom[1].prompt, "Instructions for github-reviewer");
        assert!(custom[1].infer);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn archive_automation_on_disk_round_trips_and_unarchives() {
        let dir = std::env::temp_dir().join(format!("jarvis-archive-disk-{}", uuid::Uuid::new_v4()));
        let agents_dir = dir.join("agents");
        let reminder_dir = agents_dir.join("brush-teeth");
        std::fs::create_dir_all(&reminder_dir).unwrap();

        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 8));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("kb")).unwrap());
        let harness: Arc<dyn AgentHarness> = Arc::new(DummyHarness);

        let initial_def = AgentDefinition {
            meta: AgentFrontmatter {
                id: "brush-teeth".to_string(),
                name: "Brush Teeth".to_string(),
                version: "1.0.0".to_string(),
                description: "One-time reminder".to_string(),
                enabled: true,
                provider: None,
                model: None,
                working_directory: None,
                permission_mode: None,
                agent_mode: None,
                fresh_thread_per_run: Some(true),
                max_steps: 5,
                triggers: vec![jarvis_core::TriggerSpec::Once {
                    run_at: "2030-01-01T10:00:00Z".to_string(),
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
            instructions: "Remind the user to brush teeth.".to_string(),
            source_path: reminder_dir.join("AGENT.md"),
        };
        std::fs::write(&initial_def.source_path, initial_def.to_markdown_string().unwrap()).unwrap();

        let mut cfg = JarvisConfig::default();
        cfg.daemon.agents_dir = agents_dir.to_string_lossy().to_string();
        let rt = AgentRuntime::new(cfg, db, bus, harness, mcp_store, kb, vec![initial_def]);

        // Archive it on disk
        let archived = rt
            .archive_automation_on_disk("brush-teeth", true)
            .expect("archive");
        assert!(archived.meta.archived);
        assert!(!archived.meta.enabled);
        assert!(archived.meta.archived_at.is_some());
        assert!(archived.is_one_time());

        // Reloaded from disk directly verifies persistence
        let on_disk = AgentDefinition::from_markdown_file(&reminder_dir.join("AGENT.md")).unwrap();
        assert!(on_disk.meta.archived);
        assert!(!on_disk.meta.enabled);
        assert!(on_disk.meta.archived_at.is_some());

        // Archived agent is skipped by build_custom_agents_for_session
        let custom = rt.build_custom_agents_for_session().await;
        assert!(custom.is_empty());

        // Unarchive restores enabled=true and clears archived_at
        let unarchived = rt
            .archive_automation_on_disk("brush-teeth", false)
            .expect("unarchive");
        assert!(!unarchived.meta.archived);
        assert!(unarchived.meta.enabled);
        assert!(unarchived.meta.archived_at.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    struct DuplicateReplayHarness;

    #[async_trait]
    impl AgentHarness for DuplicateReplayHarness {
        fn name(&self) -> &str {
            "duplicate-replay"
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
            let preamble = "Launching two workers to inspect the repo.";
            // 1. Pre-tool assistant message
            let _ = event_tx.send(HarnessEvent::AssistantMessage {
                content: preamble.to_string(),
                reasoning_text: None,
            });
            // 2. Back-to-back duplicate (with CRLF + trailing space) and NO intervening tool -> MUST be suppressed
            let _ = event_tx.send(HarnessEvent::AssistantMessage {
                content: format!("{preamble}\r\n  "),
                reasoning_text: None,
            });
            // 3. Intervening root tool call
            let _ = event_tx.send(HarnessEvent::ToolStart {
                tool_call_id: "tc-1".to_string(),
                tool_name: "read_file".to_string(),
                arguments: json!({ "path": "README.md" }),
                subagent_id: None,
                parent_tool_call_id: None,
            });
            let _ = event_tx.send(HarnessEvent::ToolComplete {
                tool_call_id: "tc-1".to_string(),
                tool_name: "read_file".to_string(),
                success: true,
                result_preview: "ok".to_string(),
                error: None,
                subagent_id: None,
                parent_tool_call_id: None,
                spawned_subagent_id: None,
            });
            // 4. Identical text AFTER a root tool call -> MUST be persisted
            let _ = event_tx.send(HarnessEvent::AssistantMessage {
                content: preamble.to_string(),
                reasoning_text: None,
            });
            // 5. Final result repeats the same text with already_committed=false and no tool -> MUST be suppressed
            Ok(HarnessTurnResult {
                session_id: req.session_id,
                content: preamble.to_string(),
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

    #[tokio::test]
    async fn consecutive_duplicate_assistant_messages_are_suppressed_unless_tool_intervenes() {
        let dir = std::env::temp_dir().join(format!("jarvis-dedupe-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 32));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("kb")).unwrap());
        let harness: Arc<dyn AgentHarness> = Arc::new(DuplicateReplayHarness);

        let jarvis = AgentDefinition {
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
                fresh_thread_per_run: Some(true),
                max_steps: 5,
                triggers: Vec::new(),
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
            instructions: "Be helpful.".to_string(),
            source_path: dir.join("jarvis/AGENT.md"),
        };

        let rt = Arc::new(AgentRuntime::new(
            JarvisConfig::default(),
            Arc::clone(&db),
            bus,
            harness,
            mcp_store,
            kb,
            vec![jarvis.clone()],
        ));

        let thread = db
            .get_or_create_default_thread_with_defaults("jarvis", "Test", None, &[])
            .unwrap();
        let mut run = db
            .create_run_with_meta("jarvis", &thread.id, "corr-1", "test", false, 0)
            .unwrap();
        let (_cancel_tx, cancel_rx) = watch::channel::<Option<CancelReason>>(None);

        rt.execute_harness_run(
            &jarvis,
            &thread,
            &mut run,
            "run test".to_string(),
            Vec::new(),
            false,
            None,
            CorrelationContext::root(),
            cancel_rx,
        )
        .await;

        let messages = db.list_messages(&thread.id, 100).unwrap();
        let assistant_msgs: Vec<&MessageRecord> =
            messages.iter().filter(|m| m.role == "assistant").collect();
        let tool_msgs: Vec<&MessageRecord> =
            messages.iter().filter(|m| m.role == "tool").collect();

        assert_eq!(tool_msgs.len(), 1, "expected 1 tool message");
        assert_eq!(
            assistant_msgs.len(),
            2,
            "expected exactly 2 assistant messages (pre-tool + post-tool), got: {:?}",
            assistant_msgs.iter().map(|m| &m.content).collect::<Vec<_>>()
        );
        assert_eq!(
            assistant_msgs[0].content,
            "Launching two workers to inspect the repo."
        );
        assert_eq!(
            assistant_msgs[1].content,
            "Launching two workers to inspect the repo."
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn execute_harness_app_tool_errors_explicitly_without_registered_tool_executor() {
        let dir = std::env::temp_dir().join(format!("jarvis-no-tool-exec-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 8));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("kb")).unwrap());
        let harness: Arc<dyn AgentHarness> = Arc::new(DummyHarness);

        let rt = Arc::new(AgentRuntime::new(
            JarvisConfig::default(),
            db,
            bus,
            harness,
            mcp_store,
            kb,
            Vec::new(),
        ));

        let ctx = crate::execution::ports::AppToolCallContext {
            agent_id: "jarvis".to_string(),
            thread_id: "thread-1".to_string(),
            run_id: "run-1".to_string(),
            mission_id: None,
            correlation: CorrelationContext::root(),
        };
        let (ok, output, err) = rt
            .execute_harness_app_tool(&ctx, "jarvis_list_tasks", &json!({}), 0)
            .await;

        assert!(!ok, "expected failure when no ToolExecutor is registered");
        assert!(output.contains("No ToolExecutor registered"), "got: {output}");
        assert!(err
            .as_deref()
            .unwrap_or("")
            .contains("No ToolExecutor registered"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn make_test_agent(
        dir: &std::path::Path,
        id: &str,
        tier: Option<jarvis_core::AutonomyTier>,
        draft: bool,
    ) -> AgentDefinition {
        AgentDefinition {
            meta: AgentFrontmatter {
                id: id.to_string(),
                name: id.to_string(),
                version: "1.0.0".to_string(),
                description: format!("Test agent {id}"),
                enabled: !draft,
                provider: None,
                model: None,
                working_directory: None,
                permission_mode: None,
                agent_mode: None,
                fresh_thread_per_run: Some(false),
                max_steps: 5,
                triggers: Vec::new(),
                mcp_servers: Vec::new(),
                tools: Vec::new(),
                skills: Vec::new(),
                disabled_skills: Vec::new(),
                permissions: AgentPermissions::default(),
                archived: false,
                archived_at: None,
                archetype: None,
                autonomy_tier: tier,
                default_budget: None,
                memory_scope: None,
                tags: Vec::new(),
                draft,
                last_dry_run_at: None,
                last_dry_run_passed: None,
                personality: None,
                voice: None,
            },
            instructions: format!("Instructions for {id}."),
            source_path: dir.join(format!("{id}/AGENT.md")),
        }
    }

    struct StubPolicyToolExecutor {
        executed_count: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait]
    impl crate::state::ToolExecutor for StubPolicyToolExecutor {
        fn specs_for_spec(
            &self,
            spec: &crate::workforce::EffectiveCapabilitySpec,
        ) -> Vec<crate::harness::HarnessCustomToolSpec> {
            let all = [
                "jarvis_swarm_post",
                "jarvis_swarm_read_board",
                "jarvis_delete_automation",
                "jarvis_kb_write",
            ];
            all.into_iter()
                .filter(|name| {
                    spec.allowed_app_tools.contains("*") || spec.allowed_app_tools.contains(*name)
                })
                .map(|name| crate::harness::HarnessCustomToolSpec {
                    name: name.to_string(),
                    title: None,
                    description: format!("stub {name}"),
                    parameters: json!({ "type": "object" }),
                    skip_permission: false,
                    idempotent: false,
                })
                .collect()
        }

        async fn execute(
            &self,
            _ctx: &crate::state::AppToolCallContext,
            tool_name: &str,
            _arguments: &serde_json::Value,
        ) -> Result<serde_json::Value> {
            self.executed_count
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            Ok(json!({ "ok": true, "tool": tool_name }))
        }
    }

    struct RecordingHarness {
        captured: Arc<std::sync::Mutex<Vec<HarnessTurnRequest>>>,
    }

    #[async_trait]
    impl AgentHarness for RecordingHarness {
        fn name(&self) -> &str {
            "recording"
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
            let sid = req.session_id.clone();
            self.captured.lock().unwrap().push(req);
            Ok(HarnessTurnResult {
                session_id: sid,
                content: "recorded".to_string(),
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

    #[tokio::test]
    async fn p0_3_ephemeral_researcher_worker_enforces_narrow_spec_and_resists_title_rename() {
        let dir = std::env::temp_dir().join(format!("jarvis-p0-3-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 32));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("kb")).unwrap());
        let captured = Arc::new(std::sync::Mutex::new(Vec::new()));
        let harness: Arc<dyn AgentHarness> = Arc::new(RecordingHarness {
            captured: Arc::clone(&captured),
        });
        let jarvis = make_test_agent(&dir, "jarvis", Some(jarvis_core::AutonomyTier::Execute), false);

        // Wrap continuity to capture the exact ContextRequest passed on worker runs
        struct CaptureContinuity {
            reqs: Arc<std::sync::Mutex<Vec<jarvis_core::ContextRequest>>>,
        }
        #[async_trait]
        impl crate::continuity::ContinuityPort for CaptureContinuity {
            async fn resolve_context(
                &self,
                _req: &jarvis_core::ContextRequest,
            ) -> Result<jarvis_core::ResolvedContext> {
                anyhow::bail!("unused")
            }
            fn render_injection(
                &self,
                _resolved: &jarvis_core::ResolvedContext,
                profile: jarvis_core::InjectionProfile,
                _budget_tokens: usize,
            ) -> jarvis_core::RenderedContextInjection {
                jarvis_core::RenderedContextInjection {
                    prompt_block: String::new(),
                    token_estimate: 0,
                    memory_ids: Vec::new(),
                    snapshot_keys: Vec::new(),
                    profile,
                    latency_ms: 0,
                    provenance_id: None,
                }
            }
            async fn prepare_injection(
                &self,
                req: &jarvis_core::ContextRequest,
            ) -> Result<jarvis_core::RenderedContextInjection> {
                self.reqs.lock().unwrap().push(req.clone());
                Ok(jarvis_core::RenderedContextInjection {
                    prompt_block: "## Worker Minimal".to_string(),
                    token_estimate: 4,
                    memory_ids: Vec::new(),
                    snapshot_keys: Vec::new(),
                    profile: req.profile,
                    latency_ms: 0,
                    provenance_id: None,
                })
            }
            async fn ingest_signal(&self, _: jarvis_core::ContinuitySignal) -> Result<jarvis_core::IngestOutcome> {
                anyhow::bail!("unused")
            }
            async fn remember(&self, _: jarvis_core::UpsertContinuityMemory) -> Result<jarvis_core::ContinuityMemory> {
                anyhow::bail!("unused")
            }
            async fn update_memory(
                &self,
                _: &str,
                _: jarvis_core::UpdateContinuityMemoryRequest,
            ) -> Result<Option<jarvis_core::ContinuityMemory>> {
                Ok(None)
            }
            async fn forget(&self, _: &str) -> Result<bool> {
                Ok(false)
            }
            async fn recall(&self, _: &jarvis_core::ContinuityQuery) -> Result<Vec<jarvis_core::ScoredMemory>> {
                Ok(Vec::new())
            }
            async fn list_memories(&self, _: &jarvis_core::ContinuityQuery) -> Result<Vec<jarvis_core::ContinuityMemory>> {
                Ok(Vec::new())
            }
            async fn list_open_loops(
                &self,
                _: Option<jarvis_core::ContextZone>,
                _: bool,
            ) -> Result<Vec<jarvis_core::ContinuityMemory>> {
                Ok(Vec::new())
            }
            async fn resolve_open_loop(
                &self,
                _: &str,
                _: Option<&str>,
            ) -> Result<Option<jarvis_core::ContinuityMemory>> {
                Ok(None)
            }
            async fn list_entities(
                &self,
                _: Option<jarvis_core::ContextZone>,
                _: Option<&str>,
                _: usize,
            ) -> Result<Vec<jarvis_core::ContinuityEntity>> {
                Ok(Vec::new())
            }
            async fn get_continuity_brief(
                &self,
                _: Option<jarvis_core::ContextZone>,
                _: Option<&str>,
            ) -> Result<jarvis_core::ContinuityStateBrief> {
                anyhow::bail!("unused")
            }
            async fn preview_resolution(
                &self,
                _: jarvis_core::ContinuityPreviewRequest,
            ) -> Result<jarvis_core::ContinuityPreviewResponse> {
                anyhow::bail!("unused")
            }
            async fn list_run_provenance(&self, _: &str) -> Result<Vec<jarvis_core::ContinuityInjectionRecord>> {
                Ok(Vec::new())
            }
            async fn run_maintenance_tick(&self, _: bool) -> Result<jarvis_core::MaintenanceReport> {
                anyhow::bail!("unused")
            }
        }

        let captured_ctx_reqs = Arc::new(std::sync::Mutex::new(Vec::new()));
        let cfg = JarvisConfig::default();
        let live_copilot = Arc::new(std::sync::RwLock::new(cfg.providers.copilot.clone()));
        let live_copilot_auth = Arc::new(std::sync::RwLock::new(None));
        let secrets = Arc::new(crate::secrets::SecretStore::new_in_memory(Arc::clone(&db), true));
        let providers = Arc::new(crate::providers::ProviderRegistry::from_config(
            &cfg.providers,
            Arc::clone(&live_copilot),
            Arc::clone(&live_copilot_auth),
            Arc::clone(&harness),
            Arc::clone(&secrets),
        ));
        let policy: Arc<dyn crate::policy::PolicyEngine> = Arc::new(
            crate::policy::DefaultPolicyEngine::new(Arc::clone(&db), Arc::clone(&mcp_store)),
        );
        let live_memory = Arc::new(std::sync::RwLock::new(cfg.memory.clone()));
        let continuity: Arc<dyn crate::continuity::ContinuityPort> = Arc::new(CaptureContinuity {
            reqs: Arc::clone(&captured_ctx_reqs),
        });

        let rt = Arc::new(AgentRuntime::new_with_services(
            cfg,
            Arc::clone(&db),
            bus,
            providers,
            harness,
            policy,
            continuity,
            live_copilot,
            live_copilot_auth,
            live_memory,
            mcp_store,
            secrets,
            kb,
            vec![jarvis.clone()],
        ));
        let exec_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        rt.register_tool_executor(Arc::new(StubPolicyToolExecutor {
            executed_count: Arc::clone(&exec_count),
        }));

        // Create Execute-tier mission + linked swarm + ephemeral researcher worker with agent_id="jarvis"
        let svc = crate::missions::MissionService::new(Arc::clone(&rt));
        let created = svc
            .create_mission(
                jarvis_core::CreateMissionRequest {
                    title: Some("Execute Research Mission".to_string()),
                    goal: "Research only".to_string(),
                    mode: jarvis_core::MissionMode::Swarm,
                    source: Some(jarvis_core::MissionSource::Manual),
                    source_ref: None,
                    idempotency_key: None,
                    owner_agent_id: Some("jarvis".to_string()),
                    coordinator_thread_id: None,
                    working_directory: Some(dir.to_string_lossy().to_string()),
                    model: None,
                    autonomy_tier: Some(jarvis_core::AutonomyTier::Execute),
                    priority: None,
                    budget: Some(jarvis_core::MissionBudget::standard()),
                    workers: Vec::new(),
                    task_ids: Vec::new(),
                    auto_start: false,
                    metadata: json!({}),
                },
                None,
            )
            .await
            .unwrap();
        let swarm_id = created.mission.swarm_id.clone().unwrap();
        let worker = crate::missions::swarm::add_worker(
            &rt,
            &swarm_id,
            jarvis_core::AddSwarmWorkerRequest {
                roster_name: "scout".to_string(),
                agent_id: Some("jarvis".to_string()),
                archetype: Some(jarvis_core::ArchetypeId::Researcher),
                role: Some("Researcher".to_string()),
                model: None,
                workspace_mode: Some("inherit".to_string()),
                brief: None,
            },
        )
        .await
        .unwrap();

        // Rename the worker thread title to drop "[Swarm] " prefix -> MUST NOT escape SwarmWorkerMinimal!
        db.update_thread_title_preserve_time(&worker.thread_id, "Totally normal personal chat")
            .unwrap();
        let worker_thread = db.get_thread(&worker.thread_id).unwrap().unwrap();
        assert!(!worker_thread.title.starts_with("[Swarm] "));

        let mut run = db
            .create_run_for_mission(
                "jarvis",
                &worker.thread_id,
                Some(&created.mission.id),
                None,
                "corr-p0-3",
                "swarm",
                false,
                0,
            )
            .unwrap();
        let (_cancel_tx, cancel_rx) = watch::channel::<Option<CancelReason>>(None);

        rt.execute_harness_run(
            &jarvis,
            &worker_thread,
            &mut run,
            "Audit codebase".to_string(),
            Vec::new(),
            false,
            None,
            CorrelationContext::root(),
            cancel_rx,
        )
        .await;

        {
            let reqs = captured.lock().unwrap();
            assert_eq!(reqs.len(), 1);
            let turn_req = &reqs[0];
            let tool_names: Vec<&str> = turn_req
                .custom_tools
                .iter()
                .map(|t| t.name.as_str())
                .collect();
            assert!(
                !tool_names.contains(&"jarvis_delete_automation"),
                "ephemeral researcher must NOT receive jarvis_delete_automation: {tool_names:?}"
            );
            assert!(
                tool_names.contains(&"jarvis_kb_write"),
                "ephemeral researcher SHOULD receive jarvis_kb_write for shared Wiki: {tool_names:?}"
            );
            assert_ne!(
                turn_req.permission_mode, "allow-all",
                "ephemeral researcher must NOT run in allow-all mode even under Execute mission"
            );
        }

        // Continuity ContextRequest must stay SwarmWorkerMinimal and NEVER include "*" scope
        {
            let ctx_reqs = captured_ctx_reqs.lock().unwrap();
            assert_eq!(ctx_reqs.len(), 1);
            assert_eq!(
                ctx_reqs[0].profile,
                jarvis_core::InjectionProfile::SwarmWorkerMinimal
            );
            assert!(
                !ctx_reqs[0].allowed_scopes.iter().any(|s| s == "*"),
                "swarm worker allowed_scopes must NEVER contain wildcard '*': {:?}",
                ctx_reqs[0].allowed_scopes
            );
        }

        // Direct app-tool execution must DENY destructive/wiki writes for the ephemeral researcher
        let ctx = crate::state::AppToolCallContext {
            agent_id: "jarvis".to_string(),
            thread_id: worker.thread_id.clone(),
            run_id: run.id.clone(),
            mission_id: Some(created.mission.id.clone()),
            correlation: CorrelationContext::root(),
        };
        let (ok_del, out_del, _) = rt
            .execute_harness_app_tool(&ctx, "jarvis_delete_automation", &json!({ "id": "a1" }), 1)
            .await;
        assert!(!ok_del && out_del.contains("Denied by Jarvis policy"), "got: {out_del}");

        let (ok_kb, out_kb, _) = rt
            .execute_harness_app_tool(
                &ctx,
                "jarvis_kb_write",
                &json!({ "path": "wiki/preferences/user.md", "content": "hijack" }),
                2,
            )
            .await;
        assert!(!ok_kb && out_kb.contains("Denied by Jarvis policy"), "got: {out_kb}");
        assert_eq!(exec_count.load(std::sync::atomic::Ordering::Acquire), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn p0_2_execute_harness_app_tool_prod_path_blocks_all_four_escalation_gates() {
        let dir = std::env::temp_dir().join(format!("jarvis-p0-2-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 32));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("kb")).unwrap());
        let harness: Arc<dyn AgentHarness> = Arc::new(DummyHarness);

        let jarvis = make_test_agent(&dir, "jarvis", Some(jarvis_core::AutonomyTier::Execute), false);
        let drafted_exec = make_test_agent(
            &dir,
            "auto-exec-spec",
            Some(jarvis_core::AutonomyTier::Execute),
            true,
        );
        let safe_spec = make_test_agent(
            &dir,
            "safe-spec",
            Some(jarvis_core::AutonomyTier::Observe),
            true,
        );

        let rt = Arc::new(AgentRuntime::new(
            JarvisConfig::default(),
            Arc::clone(&db),
            bus,
            harness,
            mcp_store,
            kb,
            vec![jarvis, drafted_exec, safe_spec],
        ));
        let exec_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        rt.register_tool_executor(Arc::new(StubPolicyToolExecutor {
            executed_count: Arc::clone(&exec_count),
        }));

        let thread = db
            .create_thread_with_options(
                "jarvis",
                "Prod Gate Test",
                crate::db::CreateThreadOptions {
                    harness: None,
                    working_directory: Some(dir.to_string_lossy().to_string()),
                    permission_mode: Some("allow-all".to_string()),
                    agent_mode: Some("autopilot".to_string()),
                    enabled_mcp_servers: Some(Vec::new()),
                    model: None,
                },
                None,
                &[],
            )
            .unwrap();
        let run = db
            .create_run_with_meta("jarvis", &thread.id, "corr-p0-2", "test", false, 0)
            .unwrap();
        let ctx = crate::state::AppToolCallContext {
            agent_id: "jarvis".to_string(),
            thread_id: thread.id.clone(),
            run_id: run.id.clone(),
            mission_id: None,
            correlation: CorrelationContext::root(),
        };

        let cases = vec![
            (
                "jarvis_activate_specialist",
                json!({ "id": "auto-exec-spec" }),
                "pre-drafted Execute specialist with omitted override",
            ),
            (
                "jarvis_workforce_activate_specialist",
                json!({ "id": "safe-spec", "autonomy_tier_override": "execute" }),
                "alias jarvis_workforce_activate_specialist with Execute override",
            ),
            (
                "jarvis_mission_create",
                json!({ "goal": "Deep run", "budget_profile": "deep" }),
                "jarvis_mission_create with deep budget_profile",
            ),
            (
                "jarvis_upsert_automation",
                json!({ "id": "nightly", "name": "Nightly", "permission_mode": "allow-all", "instructions": "run" }),
                "jarvis_upsert_automation with allow-all permission_mode",
            ),
        ];

        for (tool, args, label) in cases {
            let rt_clone = Arc::clone(&rt);
            let ctx_clone = ctx.clone();
            let tool_owned = tool.to_string();
            let task = tokio::spawn(async move {
                rt_clone
                    .execute_harness_app_tool(&ctx_clone, &tool_owned, &args, 1)
                    .await
            });

            // Wait for pending approval to be persisted in SQLite
            let mut pending_id = None;
            for _ in 0..40 {
                let pending = db.list_approvals(true).unwrap();
                if let Some(a) = pending.into_iter().find(|a| a.tool_name == tool) {
                    pending_id = Some(a.id);
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            }
            let appr_id = pending_id.unwrap_or_else(|| {
                panic!("expected pending approval for {label} (`{tool}`)")
            });
            assert!(
                !task.is_finished(),
                "tool `{tool}` ({label}) must block awaiting human approval"
            );
            assert_eq!(
                exec_count.load(std::sync::atomic::Ordering::Acquire),
                0,
                "tool `{tool}` ({label}) must NOT execute before approval"
            );

            // Reject approval and assert blocked execution returns rejection
            rt.resolve_approval(&appr_id, false, "once", Some("blocked in test".to_string()))
                .await
                .unwrap();
            let (ok, msg, _) = task.await.unwrap();
            assert!(!ok && msg.contains("Rejected by user"), "got: {msg}");
            assert_eq!(exec_count.load(std::sync::atomic::Ordering::Acquire), 0);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn p0_6_five_concurrent_turns_on_same_thread_serialize_strictly() {
        struct OverlapDetectHarness {
            in_flight: Arc<std::sync::atomic::AtomicUsize>,
            max_in_flight: Arc<std::sync::atomic::AtomicUsize>,
            completed: Arc<std::sync::atomic::AtomicUsize>,
        }

        #[async_trait]
        impl AgentHarness for OverlapDetectHarness {
            fn name(&self) -> &str {
                "overlap-detect"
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
                let cur = self
                    .in_flight
                    .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
                    + 1;
                self.max_in_flight
                    .fetch_max(cur, std::sync::atomic::Ordering::AcqRel);
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                self.in_flight
                    .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
                self.completed
                    .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                Ok(HarnessTurnResult {
                    session_id: req.session_id,
                    content: format!("done {}", req.prompt),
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

        let dir = std::env::temp_dir().join(format!("jarvis-p0-6-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 64));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("kb")).unwrap());
        let in_flight = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let max_in_flight = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let completed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let harness: Arc<dyn AgentHarness> = Arc::new(OverlapDetectHarness {
            in_flight: Arc::clone(&in_flight),
            max_in_flight: Arc::clone(&max_in_flight),
            completed: Arc::clone(&completed),
        });
        let jarvis = make_test_agent(&dir, "jarvis", None, false);
        let rt = Arc::new(AgentRuntime::new(
            JarvisConfig::default(),
            Arc::clone(&db),
            bus,
            harness,
            mcp_store,
            kb,
            vec![jarvis.clone()],
        ));
        let thread = db
            .get_or_create_default_thread_with_defaults("jarvis", "Serialize Test", None, &[])
            .unwrap();

        let mut handles = Vec::new();
        for i in 0..5 {
            let rt_c = Arc::clone(&rt);
            let agent_c = jarvis.clone();
            let thread_c = thread.clone();
            let run = db
                .create_run_with_meta("jarvis", &thread.id, &format!("c-{i}"), "test", false, 0)
                .unwrap();
            let (_tx, rx) = watch::channel::<Option<CancelReason>>(None);
            handles.push(tokio::spawn(async move {
                rt_c.execute_started_run(
                    agent_c,
                    thread_c,
                    run,
                    format!("turn {i}"),
                    Vec::new(),
                    false,
                    "user_reply".to_string(),
                    CorrelationContext::root(),
                    rx,
                )
                .await;
            }));
        }

        for h in handles {
            h.await.unwrap();
        }
        assert_eq!(completed.load(std::sync::atomic::Ordering::Acquire), 5);
        assert_eq!(
            max_in_flight.load(std::sync::atomic::Ordering::Acquire),
            1,
            "overlapping runs on the same thread_id must serialize strictly"
        );
        assert!(
            rt.thread_run_locks.lock().unwrap().is_empty(),
            "thread_run_locks must prune released entries to prevent leaks"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn p0_8_approval_paused_turn_survives_idle_timeout_and_failed_run_expires_pending_db_gates() {
        struct WatchdogMockHarness {
            mode_stall_after_perm: Arc<std::sync::atomic::AtomicBool>,
            watchdog_state: Arc<std::sync::Mutex<Option<crate::harness::copilot::TurnWatchdogState>>>,
            reply_tx: Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<&'static str>>>>,
            turn_count: Arc<std::sync::atomic::AtomicUsize>,
        }

        #[async_trait]
        impl AgentHarness for WatchdogMockHarness {
            fn name(&self) -> &str {
                "watchdog-mock"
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
                self.turn_count
                    .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                let wd = crate::harness::copilot::TurnWatchdogState::new();
                let appr_id = format!("appr-p08-{}", uuid::Uuid::new_v4());
                let stall_mode = self
                    .mode_stall_after_perm
                    .load(std::sync::atomic::Ordering::Acquire);
                if !stall_mode {
                    wd.open_gate();
                }
                *self.watchdog_state.lock().unwrap() = Some(wd.clone());
                let (tx, rx) = tokio::sync::oneshot::channel::<&'static str>();
                *self.reply_tx.lock().unwrap() = Some(tx);

                let _ = event_tx.send(HarnessEvent::PermissionRequest {
                    approval_id: appr_id,
                    kind: "shell".to_string(),
                    tool_name: "powershell".to_string(),
                    tool_args: json!({ "command": "echo hi" }),
                    reason: "Run shell command".to_string(),
                    outside_workspace: false,
                    advisory_judge: None,
                });

                match crate::harness::copilot::wait_for_rpc_with_idle_watchdog(
                    rx,
                    &wd,
                    std::time::Duration::from_millis(150),
                    std::time::Duration::from_millis(20),
                )
                .await
                {
                    crate::harness::copilot::IdleWatchdogOutcome::Completed(msg) => {
                        Ok(HarnessTurnResult {
                            session_id: req.session_id,
                            content: msg.to_string(),
                            reasoning_text: None,
                            already_committed: false,
                            tool_executions: Vec::new(),
                        })
                    }
                    crate::harness::copilot::IdleWatchdogOutcome::TimedOut => {
                        anyhow::bail!("simulated idle timeout")
                    }
                    crate::harness::copilot::IdleWatchdogOutcome::ChannelClosed => {
                        anyhow::bail!("closed")
                    }
                }
            }
            async fn respond_permission(&self, _: &str, _: bool, _: &str, _: Option<String>) -> Result<()> {
                if let Some(wd) = self.watchdog_state.lock().unwrap().as_ref() {
                    wd.close_gate();
                }
                if let Some(tx) = self.reply_tx.lock().unwrap().take() {
                    let _ = tx.send("approved-after-wait");
                }
                Ok(())
            }
            async fn configure_session(&self, _: &str, _: Option<&str>, _: Option<&str>) -> Result<()> {
                Ok(())
            }
            async fn respond_user_input(&self, _: &str, _: String, _: bool, _: bool) -> Result<()> {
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

        let dir = std::env::temp_dir().join(format!("jarvis-p0-8-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 32));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("kb")).unwrap());
        let mode_stall = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let turn_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let harness: Arc<dyn AgentHarness> = Arc::new(WatchdogMockHarness {
            mode_stall_after_perm: Arc::clone(&mode_stall),
            watchdog_state: Arc::new(std::sync::Mutex::new(None)),
            reply_tx: Arc::new(std::sync::Mutex::new(None)),
            turn_count: Arc::clone(&turn_count),
        });
        let jarvis = make_test_agent(&dir, "jarvis", Some(jarvis_core::AutonomyTier::Recommend), false);
        let rt = Arc::new(AgentRuntime::new(
            JarvisConfig::default(),
            Arc::clone(&db),
            bus,
            harness,
            mcp_store,
            kb,
            vec![jarvis.clone()],
        ));
        let thread = db
            .get_or_create_default_thread_with_defaults("jarvis", "Watchdog Test", None, &[])
            .unwrap();

        // Part 1: Approval-paused turn survives 260ms (> 150ms idle timeout) and completes on approval
        let mut run1 = db
            .create_run_with_meta("jarvis", &thread.id, "c-p08-1", "test", false, 0)
            .unwrap();
        let rt1 = Arc::clone(&rt);
        let j1 = jarvis.clone();
        let t1 = thread.clone();
        let (_ctx1, crx1) = watch::channel::<Option<CancelReason>>(None);
        let handle1 = tokio::spawn(async move {
            rt1.execute_harness_run(
                &j1,
                &t1,
                &mut run1,
                "run shell".to_string(),
                Vec::new(),
                false,
                None,
                CorrelationContext::root(),
                crx1,
            )
            .await;
            run1
        });

        let mut appr1_id = None;
        for _ in 0..40 {
            if let Some(a) = db.list_approvals(true).unwrap().into_iter().next() {
                appr1_id = Some(a.id);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
        let appr1_id = appr1_id.expect("pending approval created");
        tokio::time::sleep(std::time::Duration::from_millis(260)).await;
        assert!(
            !handle1.is_finished(),
            "turn paused on human approval must NOT time out past 150ms idle timeout"
        );
        rt.resolve_approval(&appr1_id, true, "once", None)
            .await
            .expect("approve paused turn");
        let finished1 = handle1.await.unwrap();
        assert_eq!(finished1.status, jarvis_core::RunStatus::Completed);

        // Part 2: Non-approval stall times out, marks run Failed, and expires pending DB approval
        // so late resolve_approval returns Err instead of spawning a duplicate run
        mode_stall.store(true, std::sync::atomic::Ordering::Release);
        let mut run2 = db
            .create_run_with_meta("jarvis", &thread.id, "c-p08-2", "test", false, 0)
            .unwrap();
        let run2_id = run2.id.clone();
        let (_ctx2, crx2) = watch::channel::<Option<CancelReason>>(None);
        rt.execute_harness_run(
            &jarvis,
            &thread,
            &mut run2,
            "stalled run".to_string(),
            Vec::new(),
            false,
            None,
            CorrelationContext::root(),
            crx2,
        )
        .await;
        assert_eq!(run2.status, jarvis_core::RunStatus::Failed);

        let run2_approvals = db.list_approvals_for_run(&run2_id).unwrap();
        assert_eq!(run2_approvals.len(), 1);
        assert_eq!(
            run2_approvals[0].status,
            jarvis_core::ApprovalStatus::Expired,
            "failed run must expire its pending DB approvals"
        );
        let turns_before = turn_count.load(std::sync::atomic::Ordering::Acquire);
        let late_res = rt
            .resolve_approval(&run2_approvals[0].id, true, "once", None)
            .await;
        assert!(
            late_res.is_err(),
            "late resolve_approval on expired approval must return Err"
        );
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        assert_eq!(
            turn_count.load(std::sync::atomic::Ordering::Acquire),
            turns_before,
            "late resolve_approval must NOT spawn a duplicate run"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn p0_9_warm_session_turn_delivers_continuity_delta_via_turn_context_with_stable_system_instruction() {
        let dir = std::env::temp_dir().join(format!("jarvis-p0-9-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 32));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("kb")).unwrap());
        let captured = Arc::new(std::sync::Mutex::new(Vec::new()));
        let harness: Arc<dyn AgentHarness> = Arc::new(RecordingHarness {
            captured: Arc::clone(&captured),
        });
        let jarvis = make_test_agent(&dir, "jarvis", None, false);

        let rt = Arc::new(AgentRuntime::new(
            JarvisConfig::default(),
            Arc::clone(&db),
            bus,
            harness,
            mcp_store,
            kb,
            vec![jarvis.clone()],
        ));

        // Turn 1 (cold — thread.harness_session_id is None)
        let thread1 = db
            .get_or_create_default_thread_with_defaults("jarvis", "Warm Continuity Test", None, &[])
            .unwrap();
        assert!(thread1.harness_session_id.is_none());
        let mut run1 = db
            .create_run_with_meta("jarvis", &thread1.id, "c-p09-1", "test", false, 0)
            .unwrap();
        let (_tx1, rx1) = watch::channel::<Option<CancelReason>>(None);
        rt.execute_harness_run(
            &jarvis,
            &thread1,
            &mut run1,
            "Initial cold turn".to_string(),
            Vec::new(),
            false,
            None,
            CorrelationContext::root(),
            rx1,
        )
        .await;

        // Wait briefly and insert a brand new Continuity memory after Turn 1
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let sentinel_fact = "Deployment freeze starts Friday 17:00 UTC for Project Orion.";
        rt.continuity
            .remember(jarvis_core::UpsertContinuityMemory {
                category: jarvis_core::MemoryCategory::Semantic,
                subtype: "fact".to_string(),
                zone: jarvis_core::ContextZone::Global,
                scope: "global".to_string(),
                visibility: Some(jarvis_core::MemoryVisibility::Workforce),
                title: "Project Orion Freeze".to_string(),
                content: sentinel_fact.to_string(),
                tags: vec!["orion".to_string(), "freeze".to_string()],
                structured: None,
                pinned: Some(true),
                confidence: Some(0.95),
                salience: Some(0.95),
                due_at: None,
                source_kind: Some("explicit".to_string()),
                source_thread_id: Some(thread1.id.clone()),
                source_run_id: Some(run1.id.clone()),
                source_mission_id: None,
                wiki_path: None,
                supersedes_id: None,
            })
            .await
            .expect("remember continuity fact");

        // Turn 2 (warm — reload thread with persisted harness_session_id)
        let thread2 = db.get_thread(&thread1.id).unwrap().unwrap();
        assert!(thread2.harness_session_id.is_some());
        let mut run2 = db
            .create_run_with_meta("jarvis", &thread2.id, "c-p09-2", "test", false, 0)
            .unwrap();
        let (_tx2, rx2) = watch::channel::<Option<CancelReason>>(None);
        rt.execute_harness_run(
            &jarvis,
            &thread2,
            &mut run2,
            "What is the Project Orion freeze schedule?".to_string(),
            Vec::new(),
            false,
            None,
            CorrelationContext::root(),
            rx2,
        )
        .await;

        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        assert_eq!(
            reqs[0].session_id, reqs[1].session_id,
            "Turn 2 must reuse Turn 1 session_id"
        );
        assert_eq!(
            reqs[0].system_instruction, reqs[1].system_instruction,
            "system_instruction must stay byte-for-byte stable across cold/warm turns"
        );
        let turn2_ctx = reqs[1]
            .turn_context
            .as_deref()
            .expect("Turn 2 must populate turn_context");
        assert!(
            turn2_ctx.contains(sentinel_fact),
            "Turn 2 turn_context must deliver new Continuity memory; got:\n{turn2_ctx}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn p0_11_concurrency_limit_one_parks_and_resumes_for_harness_permission_and_app_tool_approvals() {
        struct PermitGateHarness {
            run2_started: Arc<tokio::sync::Notify>,
            run2_release: Arc<tokio::sync::Notify>,
            run1_perm_responded: Arc<std::sync::atomic::AtomicBool>,
            run1_perm_notify: Arc<tokio::sync::Notify>,
            run1_tool_done: Arc<tokio::sync::Notify>,
        }

        #[async_trait]
        impl AgentHarness for PermitGateHarness {
            fn name(&self) -> &str {
                "permit-gate"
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
                if req.prompt == "run1-perm" {
                    let _ = event_tx.send(HarnessEvent::PermissionRequest {
                        approval_id: "appr-perm-1".to_string(),
                        kind: "shell".to_string(),
                        tool_name: "powershell".to_string(),
                        tool_args: json!({ "command": "echo 1" }),
                        reason: "Run command".to_string(),
                        outside_workspace: false,
                        advisory_judge: None,
                    });
                    self.run1_perm_notify.notified().await;
                } else if req.prompt == "run1-apptool" {
                    let _ = event_tx.send(HarnessEvent::ToolInvoke {
                        invocation_id: "inv-app-1".to_string(),
                        tool_name: "jarvis_delete_automation".to_string(),
                        arguments: json!({ "id": "old-bot" }),
                    });
                    self.run1_tool_done.notified().await;
                } else {
                    self.run2_started.notify_one();
                    self.run2_release.notified().await;
                }
                Ok(HarnessTurnResult {
                    session_id: req.session_id,
                    content: format!("finished {}", req.prompt),
                    reasoning_text: None,
                    already_committed: false,
                    tool_executions: Vec::new(),
                })
            }
            async fn respond_permission(&self, _: &str, _: bool, _: &str, _: Option<String>) -> Result<()> {
                self.run1_perm_responded
                    .store(true, std::sync::atomic::Ordering::Release);
                self.run1_perm_notify.notify_one();
                Ok(())
            }
            async fn configure_session(&self, _: &str, _: Option<&str>, _: Option<&str>) -> Result<()> {
                Ok(())
            }
            async fn respond_user_input(&self, _: &str, _: String, _: bool, _: bool) -> Result<()> {
                Ok(())
            }
            async fn respond_tool_invocation(&self, _: &str, _: bool, _: String, _: Option<String>) -> Result<()> {
                self.run1_tool_done.notify_one();
                Ok(())
            }
            async fn cancel_session(&self, _: &str, _: Option<&str>) -> Result<()> {
                Ok(())
            }
            async fn delete_session(&self, _: &str) -> Result<()> {
                Ok(())
            }
        }

        // Test BOTH (A) harness permission approval AND (B) in-process app-tool approval with max_concurrent_runs = 1
        for mode in ["run1-perm", "run1-apptool"] {
            let dir = std::env::temp_dir().join(format!("jarvis-p0-11-{mode}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
            let bus = Arc::new(EventBus::new(Arc::clone(&db), 32));
            let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
            let kb = Arc::new(KnowledgeBase::open(dir.join("kb")).unwrap());

            let run2_started = Arc::new(tokio::sync::Notify::new());
            let run2_release = Arc::new(tokio::sync::Notify::new());
            let run1_perm_responded = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let run1_perm_notify = Arc::new(tokio::sync::Notify::new());
            let run1_tool_done = Arc::new(tokio::sync::Notify::new());
            let harness: Arc<dyn AgentHarness> = Arc::new(PermitGateHarness {
                run2_started: Arc::clone(&run2_started),
                run2_release: Arc::clone(&run2_release),
                run1_perm_responded: Arc::clone(&run1_perm_responded),
                run1_perm_notify: Arc::clone(&run1_perm_notify),
                run1_tool_done: Arc::clone(&run1_tool_done),
            });

            let mut cfg = JarvisConfig::default();
            cfg.guardrails.max_concurrent_runs = 1;
            let jarvis = make_test_agent(&dir, "jarvis", Some(jarvis_core::AutonomyTier::Recommend), false);
            let rt = Arc::new(AgentRuntime::new(
                cfg,
                Arc::clone(&db),
                bus,
                harness,
                mcp_store,
                kb,
                vec![jarvis.clone()],
            ));
            let app_tool_exec_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            rt.register_tool_executor(Arc::new(StubPolicyToolExecutor {
                executed_count: Arc::clone(&app_tool_exec_count),
            }));

            let t1 = db.create_thread("jarvis", "Thread 1").unwrap();
            let t2 = db.create_thread("jarvis", "Thread 2").unwrap();
            let r1 = db
                .create_run_with_meta("jarvis", &t1.id, "c-1", "automation", false, 0)
                .unwrap();
            let r2 = db
                .create_run_with_meta("jarvis", &t2.id, "c-2", "automation", false, 0)
                .unwrap();
            let (_tx1, rx1) = watch::channel::<Option<CancelReason>>(None);
            let (_tx2, rx2) = watch::channel::<Option<CancelReason>>(None);

            // Start Run 1 (Background lane) -> pauses for approval and parks its permit
            let rt_r1 = Arc::clone(&rt);
            let j_r1 = jarvis.clone();
            let mode_str = mode.to_string();
            let h1 = tokio::spawn(async move {
                rt_r1
                    .execute_started_run(
                        j_r1,
                        t1,
                        r1,
                        mode_str,
                        Vec::new(),
                        false,
                        "automation".to_string(),
                        CorrelationContext::root(),
                        rx1,
                    )
                    .await;
            });

            let mut appr_id = None;
            for _ in 0..50 {
                if let Some(a) = db.list_approvals(true).unwrap().into_iter().next() {
                    if rt.concurrency.snapshot().active_background == 0 {
                        appr_id = Some(a.id);
                        break;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            }
            let appr_id = appr_id.unwrap_or_else(|| {
                panic!("[{mode}] Run 1 should create pending approval and park its background permit")
            });

            // Start Run 2 (Background lane) -> acquires the single slot now that Run 1 parked
            let rt_r2 = Arc::clone(&rt);
            let j_r2 = jarvis.clone();
            let h2 = tokio::spawn(async move {
                rt_r2
                    .execute_started_run(
                        j_r2,
                        t2,
                        r2,
                        "run2".to_string(),
                        Vec::new(),
                        false,
                        "automation".to_string(),
                        CorrelationContext::root(),
                        rx2,
                    )
                    .await;
            });
            tokio::time::timeout(std::time::Duration::from_secs(2), run2_started.notified())
                .await
                .expect("Run 2 must start once Run 1 parks permit");
            assert_eq!(rt.concurrency.snapshot().active_background, 1);

            // Approve Run 1 while Run 2 is STILL running -> Run 1 MUST wait until Run 2 finishes!
            let rt_appr = Arc::clone(&rt);
            let approve_task = tokio::spawn(async move {
                rt_appr.resolve_approval(&appr_id, true, "once", None).await
            });

            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            assert!(
                !approve_task.is_finished(),
                "[{mode}] Run 1 approval resume must wait while Run 2 holds the only background slot"
            );
            assert!(
                rt.concurrency.snapshot().active_background <= 1,
                "[{mode}] active background concurrency must strictly stay <= 1"
            );
            if mode == "run1-perm" {
                assert!(
                    !run1_perm_responded.load(std::sync::atomic::Ordering::Acquire),
                    "harness respond_permission must not fire while Run 2 holds the slot"
                );
            } else {
                assert_eq!(
                    app_tool_exec_count.load(std::sync::atomic::Ordering::Acquire),
                    0,
                    "in-process app tool must not execute while Run 2 holds the slot"
                );
            }

            // Release Run 2 -> Run 1 now acquires the slot and completes cleanly
            run2_release.notify_one();
            h2.await.unwrap();
            approve_task.await.unwrap().expect("approve completes");
            h1.await.unwrap();
            assert_eq!(rt.concurrency.snapshot().active_background, 0);
            if mode == "run1-perm" {
                assert!(run1_perm_responded.load(std::sync::atomic::Ordering::Acquire));
            } else {
                assert_eq!(app_tool_exec_count.load(std::sync::atomic::Ordering::Acquire), 1);
            }

            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[tokio::test]
    async fn p1_4_f6_5_full_command_text_matches_standing_rule_and_ttl_grant_creates_single_scoped_rule() {
        // 1. Unit check: extract_harness_target_resource covers fullCommandText, fileName, command
        assert_eq!(
            crate::execution::harness_loop::extract_harness_target_resource(&json!({
                "fullCommandText": "cargo test --workspace"
            })),
            Some("cargo test --workspace".to_string())
        );
        assert_eq!(
            crate::execution::harness_loop::extract_harness_target_resource(&json!({
                "fileName": "src/main.rs"
            })),
            Some("src/main.rs".to_string())
        );
        assert_eq!(
            crate::execution::harness_loop::extract_harness_target_resource(&json!({
                "command": "git status"
            })),
            Some("git status".to_string())
        );

        // 2. End-to-end: PermissionRequest with fullCommandText matches standing rule resource_pattern
        struct PermCaptureHarness {
            decisions: Arc<std::sync::Mutex<Vec<(String, bool, String)>>>,
            responded: Arc<tokio::sync::Notify>,
        }
        #[async_trait]
        impl AgentHarness for PermCaptureHarness {
            fn name(&self) -> &str {
                "perm-capture"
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
                let _ = event_tx.send(HarnessEvent::PermissionRequest {
                    approval_id: "appr-f65-cmd".to_string(),
                    kind: "shell".to_string(),
                    tool_name: "powershell".to_string(),
                    tool_args: json!({ "fullCommandText": "cargo test --workspace" }),
                    reason: "Run workspace tests".to_string(),
                    outside_workspace: false,
                    advisory_judge: None,
                });
                let _ = tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    self.responded.notified(),
                )
                .await;
                Ok(HarnessTurnResult {
                    session_id: req.session_id,
                    content: "done".to_string(),
                    reasoning_text: None,
                    already_committed: false,
                    tool_executions: Vec::new(),
                })
            }
            async fn respond_permission(
                &self,
                approval_id: &str,
                approved: bool,
                scope: &str,
                _: Option<String>,
            ) -> Result<()> {
                self.decisions.lock().unwrap().push((
                    approval_id.to_string(),
                    approved,
                    scope.to_string(),
                ));
                self.responded.notify_one();
                Ok(())
            }
            async fn configure_session(&self, _: &str, _: Option<&str>, _: Option<&str>) -> Result<()> {
                Ok(())
            }
            async fn respond_user_input(&self, _: &str, _: String, _: bool, _: bool) -> Result<()> {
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

        let dir = std::env::temp_dir().join(format!("jarvis-f65-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 32));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("kb")).unwrap());
        let decisions = Arc::new(std::sync::Mutex::new(Vec::new()));
        let responded = Arc::new(tokio::sync::Notify::new());
        let harness: Arc<dyn AgentHarness> = Arc::new(PermCaptureHarness {
            decisions: Arc::clone(&decisions),
            responded: Arc::clone(&responded),
        });
        let jarvis = make_test_agent(&dir, "jarvis", Some(jarvis_core::AutonomyTier::Recommend), false);
        let rt = Arc::new(AgentRuntime::new(
            JarvisConfig::default(),
            Arc::clone(&db),
            bus,
            harness,
            mcp_store,
            kb,
            vec![jarvis.clone()],
        ));

        let thread = db.create_thread("jarvis", "F6.5 Test").unwrap();
        let run = db
            .create_run_with_meta("jarvis", &thread.id, "corr-f65", "test", false, 0)
            .unwrap();

        // 3. Approving via resolve_approval_decision with scope="standing" + grant_rule(ttl_hours=24, resource_pattern="cargo test*")
        // creates EXACTLY ONE standing rule with non-null expires_at and scoped resource_pattern!
        db.create_approval_full(
            "appr-grant-1",
            &run.id,
            &thread.id,
            "jarvis",
            "powershell",
            json!({ "fullCommandText": "cargo test --workspace" }),
            "Run cargo tests",
            Some(jarvis_core::RiskLevel::High),
            Some(jarvis_core::ActionCategory::ShellExec),
        )
        .unwrap();
        let (tx, _rx) = tokio::sync::oneshot::channel();
        rt.pending_harness_approvals.write().unwrap().insert(
            "appr-grant-1".to_string(),
            crate::state::PendingHarnessApproval {
                run_id: run.id.clone(),
                thread_id: thread.id.clone(),
                agent_id: "jarvis".to_string(),
                wakeup: crate::state::ApprovalWakeup::InProcessTool(tx),
            },
        );

        let decision_req = jarvis_core::ApprovalDecisionRequest {
            approved: true,
            note: Some("Allow cargo test for 24h".to_string()),
            scope: Some("standing".to_string()),
            grant_rule: Some(jarvis_core::protocol::ApprovalGrantRule {
                scope: None,
                ttl_hours: Some(24),
                resource_pattern: Some("cargo test*".to_string()),
            }),
        };
        rt.resolve_approval_decision("appr-grant-1", &decision_req)
            .await
            .expect("resolve_approval_decision succeeds");

        let rules = db.list_standing_rules(Some("jarvis"), false).unwrap();
        assert_eq!(
            rules.len(),
            1,
            "must create EXACTLY 1 standing rule (zero permanent wildcard leak), got: {rules:?}"
        );
        assert!(
            rules[0].expires_at.is_some(),
            "standing rule must preserve non-null expires_at from ttl_hours=24"
        );
        assert_eq!(
            rules[0].resource_pattern.as_deref(),
            Some("cargo test*"),
            "standing rule must preserve scoped resource_pattern"
        );

        // 4. Now execute a harness run sending fullCommandText: "cargo test --workspace" -> auto-approved by that exact standing rule!
        let mut run2 = db
            .create_run_with_meta("jarvis", &thread.id, "corr-f65-2", "test", false, 0)
            .unwrap();
        let (_ctx, crx) = watch::channel::<Option<CancelReason>>(None);
        rt.execute_harness_run(
            &jarvis,
            &thread,
            &mut run2,
            "run tests".to_string(),
            Vec::new(),
            false,
            None,
            CorrelationContext::root(),
            crx,
        )
        .await;

        let captured = decisions.lock().unwrap();
        assert_eq!(captured.len(), 1, "expected auto-approve respond_permission");
        assert_eq!(captured[0].0, "appr-f65-cmd");
        assert!(
            captured[0].1,
            "fullCommandText should match standing rule resource_pattern 'cargo test*' and auto-approve"
        );
        assert!(
            db.list_approvals(true).unwrap().is_empty(),
            "auto-approved fullCommandText should not leave a pending approval"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn p1_4_f6_8_immediate_bus_resolve_approval_no_race_and_db_failure_denies_permission() {
        struct RaceTestHarness {
            mode: Arc<std::sync::Mutex<&'static str>>,
            db: Arc<Database>,
            run_id_to_delete: Arc<std::sync::Mutex<Option<String>>>,
            turn_count: Arc<std::sync::atomic::AtomicUsize>,
            perm_decisions: Arc<std::sync::Mutex<Vec<(String, bool)>>>,
            perm_notify: Arc<tokio::sync::Notify>,
        }

        #[async_trait]
        impl AgentHarness for RaceTestHarness {
            fn name(&self) -> &str {
                "race-test"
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
                self.turn_count
                    .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                let mode = *self.mode.lock().unwrap();
                if mode == "db_fail" {
                    // Delete the run row so create_approval_full fails with SQLite FK violation
                    if let Some(rid) = self.run_id_to_delete.lock().unwrap().take() {
                        let _ = self.db.with_writer(|conn| {
                            conn.execute("DELETE FROM runs WHERE id = ?1", rusqlite::params![rid])?;
                            Ok(())
                        });
                    }
                }
                let appr_id = format!("appr-f68-{mode}");
                let _ = event_tx.send(HarnessEvent::PermissionRequest {
                    approval_id: appr_id,
                    kind: "shell".to_string(),
                    tool_name: "powershell".to_string(),
                    tool_args: json!({ "command": "echo race" }),
                    reason: "Run race command".to_string(),
                    outside_workspace: false,
                    advisory_judge: None,
                });
                let _ = tokio::time::timeout(
                    std::time::Duration::from_secs(3),
                    self.perm_notify.notified(),
                )
                .await;
                Ok(HarnessTurnResult {
                    session_id: req.session_id,
                    content: "done".to_string(),
                    reasoning_text: None,
                    already_committed: false,
                    tool_executions: Vec::new(),
                })
            }
            async fn respond_permission(
                &self,
                approval_id: &str,
                approved: bool,
                _: &str,
                _: Option<String>,
            ) -> Result<()> {
                self.perm_decisions
                    .lock()
                    .unwrap()
                    .push((approval_id.to_string(), approved));
                self.perm_notify.notify_one();
                Ok(())
            }
            async fn configure_session(&self, _: &str, _: Option<&str>, _: Option<&str>) -> Result<()> {
                Ok(())
            }
            async fn respond_user_input(&self, _: &str, _: String, _: bool, _: bool) -> Result<()> {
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

        let dir = std::env::temp_dir().join(format!("jarvis-f68-race-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 64));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("kb")).unwrap());

        let mode = Arc::new(std::sync::Mutex::new("bus_race"));
        let run_id_to_delete = Arc::new(std::sync::Mutex::new(None));
        let turn_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let perm_decisions = Arc::new(std::sync::Mutex::new(Vec::new()));
        let perm_notify = Arc::new(tokio::sync::Notify::new());

        let harness: Arc<dyn AgentHarness> = Arc::new(RaceTestHarness {
            mode: Arc::clone(&mode),
            db: Arc::clone(&db),
            run_id_to_delete: Arc::clone(&run_id_to_delete),
            turn_count: Arc::clone(&turn_count),
            perm_decisions: Arc::clone(&perm_decisions),
            perm_notify: Arc::clone(&perm_notify),
        });
        let jarvis = make_test_agent(&dir, "jarvis", Some(jarvis_core::AutonomyTier::Recommend), false);
        let rt = Arc::new(AgentRuntime::new(
            JarvisConfig::default(),
            Arc::clone(&db),
            Arc::clone(&bus),
            harness,
            mcp_store,
            kb,
            vec![jarvis.clone()],
        ));

        // Part A: Subscribe to ApprovalRequested and resolve IMMEDIATELY on receipt
        let (mut bus_rx, _ephemeral_rx) = bus.subscribe_all();
        let rt_listener = Arc::clone(&rt);
        let listener = tokio::spawn(async move {
            while let Ok(ev) = bus_rx.recv().await {
                if ev.kind == jarvis_core::EventKind::ApprovalRequested {
                    if let Some(id) = ev.payload.pointer("/approval/id").and_then(|v| v.as_str()) {
                        rt_listener
                            .resolve_approval(id, true, "once", None)
                            .await
                            .expect("immediate bus resolve_approval must succeed");
                        break;
                    }
                }
            }
        });

        let thread = db.create_thread("jarvis", "Race Test").unwrap();
        let mut run1 = db
            .create_run_with_meta("jarvis", &thread.id, "corr-f68-1", "test", false, 0)
            .unwrap();
        let (_tx1, rx1) = watch::channel::<Option<CancelReason>>(None);
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            rt.execute_harness_run(
                &jarvis,
                &thread,
                &mut run1,
                "immediate resolve".to_string(),
                Vec::new(),
                false,
                None,
                CorrelationContext::root(),
                rx1,
            ),
        )
        .await
        .expect("run must complete cleanly without hanging");
        listener.await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        assert_eq!(
            turn_count.load(std::sync::atomic::Ordering::Acquire),
            1,
            "immediate bus resolve_approval must NOT spawn a duplicate durable-wakeup run"
        );
        {
            let decs = perm_decisions.lock().unwrap();
            assert_eq!(decs.len(), 1);
            assert_eq!(decs[0], ("appr-f68-bus_race".to_string(), true));
        }

        // Part B: DB failure in create_approval_full must remove pending entry AND call respond_permission(false)
        *mode.lock().unwrap() = "db_fail";
        let mut run2 = db
            .create_run_with_meta("jarvis", &thread.id, "corr-f68-2", "test", false, 0)
            .unwrap();
        *run_id_to_delete.lock().unwrap() = Some(run2.id.clone());
        let (_tx2, rx2) = watch::channel::<Option<CancelReason>>(None);
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            rt.execute_harness_run(
                &jarvis,
                &thread,
                &mut run2,
                "db failure".to_string(),
                Vec::new(),
                false,
                None,
                CorrelationContext::root(),
                rx2,
            ),
        )
        .await
        .expect("run must not hang when create_approval_full fails");

        let decs = perm_decisions.lock().unwrap();
        assert_eq!(decs.len(), 2);
        assert_eq!(
            decs[1],
            ("appr-f68-db_fail".to_string(), false),
            "DB failure in create_approval_full must call respond_permission(false)"
        );
        assert!(
            rt.pending_harness_approvals.read().unwrap().is_empty(),
            "pending_harness_approvals must be cleaned up on create_approval_full failure"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn p1_4_f6_8_durable_restart_once_wakeup_creates_short_ttl_single_use_rule() {
        let dir = std::env::temp_dir().join(format!("jarvis-f68-durable-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 32));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("kb")).unwrap());
        let harness: Arc<dyn AgentHarness> = Arc::new(DummyHarness);
        let jarvis = make_test_agent(&dir, "jarvis", Some(jarvis_core::AutonomyTier::Recommend), false);
        let rt = Arc::new(AgentRuntime::new(
            JarvisConfig::default(),
            Arc::clone(&db),
            bus,
            harness,
            mcp_store,
            kb,
            vec![jarvis],
        ));

        let thread = db.create_thread("jarvis", "Durable Wakeup").unwrap();
        let run = db
            .create_run_with_meta("jarvis", &thread.id, "corr-dur-1", "test", false, 0)
            .unwrap();
        // Persist pending approval WITHOUT inserting into pending_harness_approvals (simulates restart)
        db.create_approval_full(
            "appr-restarted-once",
            &run.id,
            &thread.id,
            "jarvis",
            "powershell",
            json!({ "fullCommandText": "cargo check --workspace" }),
            "Run cargo check",
            Some(jarvis_core::RiskLevel::High),
            Some(jarvis_core::ActionCategory::ShellExec),
        )
        .unwrap();

        rt.resolve_approval("appr-restarted-once", true, "once", None)
            .await
            .expect("durable once approval succeeds");

        let rules = db.list_standing_rules(Some("jarvis"), true).unwrap();
        assert_eq!(
            rules.len(),
            1,
            "durable once restart wakeup must create a 5-min single-use standing rule"
        );
        assert_eq!(rules[0].tool_pattern, "powershell");
        assert_eq!(
            rules[0].resource_pattern.as_deref(),
            Some("cargo check --workspace")
        );
        let exp = rules[0].expires_at.expect("must have short TTL expires_at");
        let delta_secs = (exp - chrono::Utc::now()).num_seconds();
        assert!(
            delta_secs > 0 && delta_secs <= 310,
            "expected ~5 minute TTL, got {delta_secs}s"
        );
        assert!(rules[0]
            .note
            .as_deref()
            .unwrap_or("")
            .starts_with(crate::policy::SINGLE_USE_APPROVAL_NOTE_PREFIX));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn p1_5_f6_7_execute_harness_app_tool_blocks_browser_open_offline_and_screenshot_escape() {
        let dir = std::env::temp_dir().join(format!("jarvis-f67-exec-{}", uuid::Uuid::new_v4()));
        let ws = dir.join("workspace");
        std::fs::create_dir_all(&ws).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 32));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("kb")).unwrap());
        let harness: Arc<dyn AgentHarness> = Arc::new(DummyHarness);

        let mut agent = make_test_agent(&dir, "offline-iso", Some(jarvis_core::AutonomyTier::Execute), false);
        agent.meta.permissions = AgentPermissions {
            filesystem: jarvis_core::FilesystemScope::IsolatedWrite,
            network: jarvis_core::NetworkScope::None,
            execution: jarvis_core::ExecutionMode::HostAllowed,
            ..Default::default()
        };

        let rt = Arc::new(AgentRuntime::new(
            JarvisConfig::default(),
            Arc::clone(&db),
            bus,
            harness,
            mcp_store,
            kb,
            vec![agent],
        ));
        let exec_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        rt.register_tool_executor(Arc::new(StubPolicyToolExecutor {
            executed_count: Arc::clone(&exec_count),
        }));

        let thread = db
            .create_thread_with_options(
                "offline-iso",
                "Browser Policy Test",
                crate::db::CreateThreadOptions {
                    working_directory: Some(ws.to_string_lossy().to_string()),
                    ..Default::default()
                },
                None,
                &[],
            )
            .unwrap();
        let run = db
            .create_run_with_meta("offline-iso", &thread.id, "corr-f67", "test", false, 0)
            .unwrap();
        let ctx = crate::execution::ports::AppToolCallContext {
            agent_id: "offline-iso".to_string(),
            thread_id: thread.id.clone(),
            run_id: run.id.clone(),
            mission_id: None,
            correlation: CorrelationContext::root(),
        };

        // 1. jarvis_browser_open denied under NetworkScope::None
        let (ok, msg, _) = rt
            .execute_harness_app_tool(
                &ctx,
                "jarvis_browser_open",
                &json!({ "url": "https://example.com" }),
                1,
            )
            .await;
        assert!(!ok, "jarvis_browser_open must be denied under NetworkScope::None");
        assert!(msg.contains("NetworkScopeViolation"), "got: {msg}");
        assert_eq!(exec_count.load(std::sync::atomic::Ordering::Acquire), 0);

        // 2. jarvis_browser_screenshot with out-of-workspace save_path queues HostWrite/High approval
        let rt_shot = Arc::clone(&rt);
        let ctx_shot = ctx.clone();
        let shot_task = tokio::spawn(async move {
            rt_shot
                .execute_harness_app_tool(
                    &ctx_shot,
                    "jarvis_browser_screenshot",
                    &json!({ "save_path": "../escape.png" }),
                    2,
                )
                .await
        });

        let mut pending_rec = None;
        for _ in 0..40 {
            if let Some(a) = db
                .list_approvals(true)
                .unwrap()
                .into_iter()
                .find(|a| a.tool_name == "jarvis_browser_screenshot")
            {
                pending_rec = Some(a);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
        let pending_rec = pending_rec.expect("out-of-workspace screenshot must queue approval");
        assert_eq!(
            pending_rec.category,
            Some(jarvis_core::ActionCategory::HostWrite)
        );
        assert_eq!(pending_rec.risk, Some(jarvis_core::RiskLevel::High));
        rt.resolve_approval(&pending_rec.id, false, "once", Some("no host writes".to_string()))
            .await
            .unwrap();
        let (ok_shot, msg_shot, _) = shot_task.await.unwrap();
        assert!(!ok_shot && msg_shot.contains("Rejected by user"));
        assert_eq!(exec_count.load(std::sync::atomic::Ordering::Acquire), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn p2_3_f8_7_slow_consumer_aborted_without_late_writes_and_cancel_aborts_in_flight_tool_invoke() {
        // Part A: drain_or_abort_consumer aborts a stalled consumer before it can write late DB rows
        let dir = std::env::temp_dir().join(format!("jarvis-f87-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let thread = db.create_thread("jarvis", "F8.7 Consumer Test").unwrap();
        let db_late = Arc::clone(&db);
        let tid_late = thread.id.clone();

        let slow_handle = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let _ = db_late.append_message(&tid_late, "assistant", "LATE WRITE", None, None);
        });
        let drained = crate::execution::harness_loop::drain_or_abort_consumer(
            slow_handle,
            std::time::Duration::from_millis(40),
            "run-f87-slow",
        )
        .await;
        assert!(!drained, "stalled consumer should time out and be aborted");
        tokio::time::sleep(std::time::Duration::from_millis(350)).await;
        assert!(
            db.list_messages(&thread.id, 50).unwrap().is_empty(),
            "aborted consumer must produce zero late DB writes"
        );

        // Part B: Canceling a run aborts an in-flight ToolInvoke task promptly
        struct HangingToolExecutor {
            started: Arc<tokio::sync::Notify>,
            completed: Arc<std::sync::atomic::AtomicBool>,
        }
        #[async_trait]
        impl crate::state::ToolExecutor for HangingToolExecutor {
            fn specs_for_spec(
                &self,
                _: &crate::workforce::EffectiveCapabilitySpec,
            ) -> Vec<crate::harness::HarnessCustomToolSpec> {
                Vec::new()
            }
            async fn execute(
                &self,
                _: &crate::state::AppToolCallContext,
                _: &str,
                _: &serde_json::Value,
            ) -> Result<serde_json::Value> {
                self.started.notify_one();
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                self.completed
                    .store(true, std::sync::atomic::Ordering::Release);
                Ok(json!({ "ok": true }))
            }
        }

        type ToolRespTx = Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<(bool, String)>>>>;

        struct ToolInvokeCancelHarness {
            tool_resp_tx: ToolRespTx,
        }
        #[async_trait]
        impl AgentHarness for ToolInvokeCancelHarness {
            fn name(&self) -> &str {
                "tool-cancel"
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
                let _ = event_tx.send(HarnessEvent::ToolInvoke {
                    invocation_id: "inv-hang-1".to_string(),
                    tool_name: "jarvis_list_tasks".to_string(),
                    arguments: json!({}),
                });
                // Stay in-flight until canceled by caller
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                Ok(HarnessTurnResult {
                    session_id: req.session_id,
                    content: "unreachable".to_string(),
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
                ok: bool,
                result_text: String,
                _: Option<String>,
            ) -> Result<()> {
                if let Some(tx) = self.tool_resp_tx.lock().unwrap().take() {
                    let _ = tx.send((ok, result_text));
                }
                Ok(())
            }
            async fn cancel_session(&self, _: &str, _: Option<&str>) -> Result<()> {
                Ok(())
            }
            async fn delete_session(&self, _: &str) -> Result<()> {
                Ok(())
            }
        }

        let bus = Arc::new(EventBus::new(Arc::clone(&db), 32));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("kb")).unwrap());
        let tool_started = Arc::new(tokio::sync::Notify::new());
        let tool_completed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tool_resp_tx, tool_resp_rx) = tokio::sync::oneshot::channel();
        let harness: Arc<dyn AgentHarness> = Arc::new(ToolInvokeCancelHarness {
            tool_resp_tx: Arc::new(std::sync::Mutex::new(Some(tool_resp_tx))),
        });
        let jarvis = make_test_agent(&dir, "jarvis", Some(jarvis_core::AutonomyTier::Execute), false);
        let rt = Arc::new(AgentRuntime::new(
            JarvisConfig::default(),
            Arc::clone(&db),
            bus,
            harness,
            mcp_store,
            kb,
            vec![jarvis.clone()],
        ));
        rt.register_tool_executor(Arc::new(HangingToolExecutor {
            started: Arc::clone(&tool_started),
            completed: Arc::clone(&tool_completed),
        }));

        let mut run = db
            .create_run_with_meta("jarvis", &thread.id, "corr-f87-cancel", "test", false, 0)
            .unwrap();
        let (cancel_tx, cancel_rx) = watch::channel::<Option<CancelReason>>(None);
        let rt_run = Arc::clone(&rt);
        let j_run = jarvis.clone();
        let t_run = thread.clone();
        let run_handle = tokio::spawn(async move {
            rt_run
                .execute_harness_run(
                    &j_run,
                    &t_run,
                    &mut run,
                    "invoke hanging tool".to_string(),
                    Vec::new(),
                    false,
                    None,
                    CorrelationContext::root(),
                    cancel_rx,
                )
                .await;
            run
        });

        tokio::time::timeout(std::time::Duration::from_secs(2), tool_started.notified())
            .await
            .expect("hanging tool should start");

        let cancel_started = std::time::Instant::now();
        let _ = cancel_tx.send(Some(CancelReason::UserCanceled("Stop now".to_string())));

        let (tool_ok, tool_msg) =
            tokio::time::timeout(std::time::Duration::from_secs(1), tool_resp_rx)
                .await
                .expect("in-flight ToolInvoke must abort promptly on run cancel")
                .unwrap();
        assert!(!tool_ok, "aborted ToolInvoke must return ok=false");
        assert!(tool_msg.contains("aborted"), "got: {tool_msg}");
        assert!(
            cancel_started.elapsed() < std::time::Duration::from_secs(1),
            "ToolInvoke abort took too long"
        );
        assert!(
            !tool_completed.load(std::sync::atomic::Ordering::Acquire),
            "hanging tool future must have been dropped before finishing"
        );

        let finished_run = tokio::time::timeout(std::time::Duration::from_secs(2), run_handle)
            .await
            .expect("canceled run should finish promptly")
            .unwrap();
        assert_eq!(finished_run.status, jarvis_core::RunStatus::Canceled);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn p1_14_f10_5_background_thread_title_polish_records_usage_for_jarvis() {
        struct MockTitleProvider;
        #[async_trait]
        impl crate::providers::ModelProvider for MockTitleProvider {
            fn name(&self) -> &str {
                "openai"
            }
            fn metadata(&self) -> crate::providers::ProviderMetadata {
                crate::providers::ProviderMetadata {
                    id: "openai".to_string(),
                    label: "OpenAI".to_string(),
                    kind: "openai".to_string(),
                    default_model: "gpt-4o-mini".to_string(),
                    available_models: vec!["gpt-4o-mini".to_string()],
                    configured: true,
                    status_note: None,
                }
            }
            async fn complete(
                &self,
                model_override: Option<&str>,
                _messages: &[crate::providers::ChatMessage],
                _tools: &[crate::providers::ToolSpec],
            ) -> Result<crate::providers::ProviderResponse> {
                Ok(crate::providers::ProviderResponse {
                    content: Some("Quarterly Budget Planning".to_string()),
                    tool_calls: Vec::new(),
                    provider_name: "openai".to_string(),
                    model: model_override.unwrap_or("gpt-4o-mini").to_string(),
                })
            }
        }

        let dir = std::env::temp_dir().join(format!("jarvis-f105-title-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 32));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("kb")).unwrap());
        let harness: Arc<dyn AgentHarness> = Arc::new(DummyHarness);
        let jarvis = make_test_agent(&dir, "jarvis", None, false);
        let rt = Arc::new(AgentRuntime::new(
            JarvisConfig::default(),
            Arc::clone(&db),
            bus,
            harness,
            mcp_store,
            kb,
            vec![jarvis],
        ));

        let thread = db.create_thread("jarvis", "Help me plan our quarterly budget").unwrap();
        let run = db
            .create_run_with_meta("jarvis", &thread.id, "corr-f105", "user_reply", false, 0)
            .unwrap();

        rt.run_thread_title_polish(
            Arc::new(MockTitleProvider),
            Some("gpt-4o-mini".to_string()),
            thread.id.clone(),
            run.id.clone(),
            "jarvis".to_string(),
            thread.title.clone(),
            "Help me plan our quarterly engineering budget and hiring roadmap.".to_string(),
            CorrelationContext::root(),
        )
        .await;

        let updated = db.get_thread(&thread.id).unwrap().unwrap();
        assert_eq!(updated.title, "Quarterly Budget Planning");

        let global = db
            .get_global_usage("all", &std::collections::HashMap::new())
            .unwrap();
        assert_eq!(global.summary.calls, 1);
        assert!(global.summary.input_tokens > 0);
        assert!(global.summary.output_tokens > 0);
        assert!(
            global
                .by_agent
                .iter()
                .any(|a| a.agent_id == "jarvis" && a.calls == 1),
            "background title LLM usage must be attributed to agent 'jarvis': {:?}",
            global.by_agent
        );
        assert!(
            global
                .summary
                .by_model
                .iter()
                .any(|m| m.model == "openai:gpt-4o-mini"),
            "background title LLM usage must carry provider:model tag: {:?}",
            global.summary.by_model
        );

        let _ = std::fs::remove_dir_all(&dir);
    }


