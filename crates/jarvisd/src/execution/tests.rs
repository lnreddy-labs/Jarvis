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
