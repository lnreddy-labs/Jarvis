use super::events::{
    collect_lagged_events, extract_event_external_key, EventTriggerCursor, SEEN_EVENT_ID_CAP,
};
use super::*;
use crate::bus::EventBus;
use crate::db::Database;
use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
use crate::mcp_store::McpStore;
use crate::wiki::KnowledgeBase;
use async_trait::async_trait;
use chrono::{Datelike, Local, NaiveDate, TimeZone, Weekday};
use jarvis_core::{
    BusEvent, CorrelationContext, EventKind, HarnessCapabilities, HarnessToolSummary, JarvisConfig,
    SchedulerConfig,
};
use serde_json::json;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};
use tokio::sync::mpsc;

fn local_dt(year: i32, month: u32, day: u32, hour: u32) -> DateTime<Local> {
    let naive = NaiveDate::from_ymd_opt(year, month, day)
        .expect("valid date")
        .and_hms_opt(hour, 15, 0)
        .expect("valid time");
    Local
        .from_local_datetime(&naive)
        .earliest()
        .expect("valid local datetime")
}

#[test]
fn quiet_hours_normal_range() {
    let cfg = SchedulerConfig {
        quiet_hours_start: Some(9),
        quiet_hours_end: Some(17),
        weekdays_only: false,
        ..SchedulerConfig::default()
    };
    let mon = |hour| local_dt(2026, 1, 5, hour);
    assert_eq!(mon(12).weekday(), Weekday::Mon);

    assert!(!is_within_quiet_hours(mon(8), &cfg));
    assert!(is_within_quiet_hours(mon(9), &cfg));
    assert!(is_within_quiet_hours(mon(12), &cfg));
    assert!(is_within_quiet_hours(mon(16), &cfg));
    assert!(!is_within_quiet_hours(mon(17), &cfg));
    assert!(!is_within_quiet_hours(mon(23), &cfg));
}

#[test]
fn quiet_hours_overnight_wrap() {
    let cfg = SchedulerConfig {
        quiet_hours_start: Some(22),
        quiet_hours_end: Some(7),
        weekdays_only: false,
        ..SchedulerConfig::default()
    };
    let mon = |hour| local_dt(2026, 1, 5, hour);

    assert!(!is_within_quiet_hours(mon(21), &cfg));
    assert!(is_within_quiet_hours(mon(22), &cfg));
    assert!(is_within_quiet_hours(mon(23), &cfg));
    assert!(is_within_quiet_hours(mon(0), &cfg));
    assert!(is_within_quiet_hours(mon(6), &cfg));
    assert!(!is_within_quiet_hours(mon(7), &cfg));
    assert!(!is_within_quiet_hours(mon(12), &cfg));
}

#[test]
fn quiet_hours_equal_bounds_disabled() {
    let cfg = SchedulerConfig {
        quiet_hours_start: Some(10),
        quiet_hours_end: Some(10),
        weekdays_only: false,
        ..SchedulerConfig::default()
    };
    let mon = |hour| local_dt(2026, 1, 5, hour);

    assert!(!is_within_quiet_hours(mon(10), &cfg));
    assert!(!is_within_quiet_hours(mon(0), &cfg));
    assert!(!is_within_quiet_hours(mon(23), &cfg));
}

#[test]
fn quiet_hours_weekdays_only() {
    let cfg = SchedulerConfig {
        quiet_hours_start: None,
        quiet_hours_end: None,
        weekdays_only: true,
        ..SchedulerConfig::default()
    };
    let mon = local_dt(2026, 1, 5, 14);
    let sat = local_dt(2026, 1, 10, 14);
    let sun = local_dt(2026, 1, 11, 14);
    assert_eq!(mon.weekday(), Weekday::Mon);
    assert_eq!(sat.weekday(), Weekday::Sat);
    assert_eq!(sun.weekday(), Weekday::Sun);

    assert!(!is_within_quiet_hours(mon, &cfg));
    assert!(is_within_quiet_hours(sat, &cfg));
    assert!(is_within_quiet_hours(sun, &cfg));
}

#[test]
fn quiet_hours_clamps_out_of_range_hours() {
    let cfg = SchedulerConfig {
        quiet_hours_start: Some(25), // clamped to 23
        quiet_hours_end: Some(7),
        weekdays_only: false,
        ..SchedulerConfig::default()
    };
    let mon = |hour| local_dt(2026, 1, 5, hour);

    assert!(!is_within_quiet_hours(mon(22), &cfg));
    assert!(is_within_quiet_hours(mon(23), &cfg));
    assert!(is_within_quiet_hours(mon(3), &cfg));
    assert!(!is_within_quiet_hours(mon(7), &cfg));
}

#[test]
fn backoff_computes_exponential_and_caps() {
    assert_eq!(compute_backoff_secs(0, 60, 1800), 0);
    assert_eq!(compute_backoff_secs(1, 60, 1800), 60);
    assert_eq!(compute_backoff_secs(2, 60, 1800), 120);
    assert_eq!(compute_backoff_secs(3, 60, 1800), 240);
    assert_eq!(compute_backoff_secs(4, 60, 1800), 480);
    assert_eq!(compute_backoff_secs(5, 60, 1800), 960);
    assert_eq!(compute_backoff_secs(6, 60, 1800), 1800);
    assert_eq!(compute_backoff_secs(100, 60, 1800), 1800);
    assert_eq!(compute_backoff_secs(u32::MAX, 60, 1800), 1800);
    assert_eq!(compute_backoff_secs(2, 0, 1800), 0);
    assert_eq!(compute_backoff_secs(2, 60, 0), 0);
    assert_eq!(compute_backoff_secs(1, 500, 100), 100);
}

#[test]
fn validate_triggers_accepts_rfc3339_once_and_rejects_invalid() {
    assert!(validate_triggers(&[TriggerSpec::Once {
        run_at: "2026-12-22T22:00:00+05:30".to_string(),
    }])
    .is_ok());
    assert!(validate_triggers(&[TriggerSpec::Once {
        run_at: "2026-12-22T16:30:00Z".to_string(),
    }])
    .is_ok());
    assert!(validate_triggers(&[TriggerSpec::Once {
        run_at: "not-a-timestamp".to_string(),
    }])
    .is_err());
    assert!(validate_triggers(&[TriggerSpec::Once {
        run_at: "   ".to_string(),
    }])
    .is_err());
}

#[test]
fn next_run_for_agent_handles_once_archived_and_draft() {
    let sched = SchedulerManager::new();
    let future = Utc::now() + ChronoDuration::hours(2);
    let past = Utc::now() - ChronoDuration::hours(2);

    let make_def = |enabled: bool, archived: bool, draft: bool, run_at: DateTime<Utc>| AgentDefinition {
        meta: jarvis_core::AgentFrontmatter {
            id: "one-shot".to_string(),
            name: "One Shot".to_string(),
            version: "1.0.0".to_string(),
            description: String::new(),
            enabled,
            provider: None,
            model: None,
            working_directory: None,
            permission_mode: None,
            agent_mode: None,
            fresh_thread_per_run: Some(true),
            max_steps: 5,
            triggers: vec![TriggerSpec::Once {
                run_at: run_at.to_rfc3339(),
            }],
            mcp_servers: Vec::new(),
            tools: Vec::new(),
            permissions: jarvis_core::AgentPermissions::default(),
            archived,
            archived_at: archived.then(|| Utc::now().to_rfc3339()),
            archetype: None,
            autonomy_tier: None,
            default_budget: None,
            memory_scope: None,
            tags: Vec::new(),
            draft,
            last_dry_run_at: None,
            last_dry_run_passed: None,
            personality: None,
            voice: None,
        },
        instructions: "Remind me".to_string(),
        source_path: PathBuf::from("AGENT.md"),
    };

    let active_future = make_def(true, false, false, future);
    let next = sched
        .next_run_for_agent(&active_future)
        .expect("future once has next_run");
    assert_eq!(next.timestamp(), future.timestamp());

    // Past once has no next_run
    let active_past = make_def(true, false, false, past);
    assert!(sched.next_run_for_agent(&active_past).is_none());

    // Archived agent always has None even if enabled & future
    let archived_future = make_def(true, true, false, future);
    assert!(sched.next_run_for_agent(&archived_future).is_none());

    // Draft specialist always has None even if enabled & future
    let draft_future = make_def(true, false, true, future);
    assert!(sched.next_run_for_agent(&draft_future).is_none());

    // Disabled agent always has None
    let disabled_future = make_def(false, false, false, future);
    assert!(sched.next_run_for_agent(&disabled_future).is_none());
}

#[test]
fn event_topic_matches_exact_wildcards_and_negative_cases() {
    // Exact & case-insensitive / trimmed
    assert!(event_topic_matches("inbox.outlook.email", "inbox.outlook.email"));
    assert!(event_topic_matches(" Inbox.Outlook.Email ", "inbox.outlook.email"));
    assert!(!event_topic_matches("inbox.outlook.email", "inbox.jira.email"));

    // Single-segment wildcard `*` in middle
    assert!(event_topic_matches("agent.*.completed", "agent.coder.completed"));
    assert!(!event_topic_matches("agent.*.completed", "agent.a.b.completed"));
    assert!(!event_topic_matches("agent.*.completed", "agent.completed"));

    // Trailing `.*` matches one or more remaining segments
    assert!(event_topic_matches("inbox.outlook.*", "inbox.outlook.email"));
    assert!(event_topic_matches("inbox.outlook.*", "inbox.outlook.mail.received"));
    assert!(!event_topic_matches("inbox.outlook.*", "inbox.outlook"));

    // Multi-segment `**`
    assert!(event_topic_matches("inbox.**", "inbox.github.pr.opened"));
    assert!(event_topic_matches("agent.**.completed", "agent.team.coder.completed"));
    assert!(event_topic_matches("**", "anything.at.all"));
    assert!(!event_topic_matches("agent.**.completed", "agent.completed"));

    // Empty / malformed
    assert!(!event_topic_matches("", "inbox.outlook.email"));
    assert!(!event_topic_matches("   ", "inbox.outlook.email"));
    assert!(!event_topic_matches("inbox.*", ""));
}

#[test]
fn filename_matches_watch_patterns_globs_and_exclusions() {
    // Hidden dotfiles, Office locks, partial downloads, OS junk always excluded
    assert!(!filename_matches_watch_patterns(".DS_Store", &[]));
    assert!(!filename_matches_watch_patterns(".hidden.pdf", &["*.pdf".into()]));
    assert!(!filename_matches_watch_patterns("~$report.docx", &[]));
    assert!(!filename_matches_watch_patterns("download.crdownload", &[]));
    assert!(!filename_matches_watch_patterns("notes.tmp", &[]));
    assert!(!filename_matches_watch_patterns("video.part", &[]));
    assert!(!filename_matches_watch_patterns("archive.download", &[]));
    assert!(!filename_matches_watch_patterns("Thumbs.db", &[]));
    assert!(!filename_matches_watch_patterns("desktop.ini", &[]));

    // Empty patterns matches any normal file
    assert!(filename_matches_watch_patterns("invoice.pdf", &[]));
    assert!(filename_matches_watch_patterns("meeting-notes.md", &[]));

    // Glob patterns (case-insensitive)
    let pats = vec!["*.pdf".to_string(), "meeting-*.txt".to_string()];
    assert!(filename_matches_watch_patterns("Q4-Report.PDF", &pats));
    assert!(filename_matches_watch_patterns("meeting-2026-12-22.txt", &pats));
    assert!(!filename_matches_watch_patterns("notes.md", &pats));
    assert!(!filename_matches_watch_patterns("meeting.txt", &pats));
}

#[test]
fn validate_triggers_handles_watch_folder() {
    assert!(validate_triggers(&[TriggerSpec::WatchFolder {
        path: r"C:\Users\demo\Downloads".to_string(),
        patterns: vec!["*.pdf".to_string()],
        debounce_secs: Some(5),
    }])
    .is_ok());
    assert!(validate_triggers(&[TriggerSpec::WatchFolder {
        path: "   ".to_string(),
        patterns: vec![],
        debounce_secs: None,
    }])
    .is_err());
    assert!(validate_triggers(&[TriggerSpec::WatchFolder {
        path: "bad\0path".to_string(),
        patterns: vec![],
        debounce_secs: None,
    }])
    .is_err());
}

#[test]
fn extract_event_external_key_builds_per_agent_composite_source() {
    let jira_event = BusEvent::new(
        "inbox.jira.issue_commented",
        EventKind::InboxEventReceived,
        None,
        None,
        None,
        CorrelationContext::root(),
        json!({
            "source": "jira",
            "external_id": " PROJ-142 ",
            "title": "Fix retry backoff"
        }),
    );
    let (src_a, ext_a, title_a) =
        extract_event_external_key(&jira_event, "triage-bot").expect("has external key");
    let (src_b, ext_b, _) =
        extract_event_external_key(&jira_event, "security-bot").expect("has external key");
    assert_eq!(src_a, "jira:triage-bot");
    assert_eq!(src_b, "jira:security-bot");
    assert_eq!(ext_a, "PROJ-142");
    assert_eq!(ext_b, "PROJ-142");
    assert_eq!(title_a.as_deref(), Some("Fix retry backoff"));

    // Falls back to first dot-segment of topic when payload.source is missing/blank
    let alert_event = BusEvent::new(
        "alert.prod.anomaly",
        EventKind::InboxEventReceived,
        None,
        None,
        None,
        CorrelationContext::root(),
        json!({
            "source": "   ",
            "external_id": "inc-991",
            "subject": "Latency spike"
        }),
    );
    let (src_alert, ext_alert, title_alert) =
        extract_event_external_key(&alert_event, "oncall-bot").expect("fallback source");
    assert_eq!(src_alert, "alert:oncall-bot");
    assert_eq!(ext_alert, "inc-991");
    assert_eq!(title_alert.as_deref(), Some("Latency spike"));

    // Returns None when external_id is absent or whitespace
    let no_ext = BusEvent::new(
        "inbox.outlook.email",
        EventKind::InboxEventReceived,
        None,
        None,
        None,
        CorrelationContext::root(),
        json!({ "source": "outlook", "external_id": "   " }),
    );
    assert!(extract_event_external_key(&no_ext, "triage-bot").is_none());
}

#[test]
fn deterministic_idempotency_keys_are_stable_and_distinct() {
    let slot = DateTime::parse_from_rfc3339("2026-12-23T09:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let slot_next = DateTime::parse_from_rfc3339("2026-12-23T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc);

    // Cron key
    let k1 = cron_slot_idempotency_key("daily-briefing", slot);
    let k2 = cron_slot_idempotency_key("daily-briefing", slot);
    assert_eq!(k1, "sched:cron:daily-briefing:2026-12-23T09:00:00Z");
    assert_eq!(k1, k2);
    assert_ne!(k1, cron_slot_idempotency_key("daily-briefing", slot_next));

    // Once key
    let once_k = once_slot_idempotency_key("one-shot", slot);
    assert_eq!(once_k, "sched:once:one-shot:2026-12-23T09:00:00Z");

    // Interval key buckets deterministically within the interval window
    let t_plus_10 = slot + ChronoDuration::seconds(10);
    assert_eq!(
        interval_slot_idempotency_key("poller", slot, 60),
        interval_slot_idempotency_key("poller", t_plus_10, 60)
    );
    assert_ne!(
        interval_slot_idempotency_key("poller", slot, 60),
        interval_slot_idempotency_key("poller", slot + ChronoDuration::seconds(60), 60)
    );

    // Event key
    let ev_k = event_idempotency_key("security-triage", "evt-12345");
    assert_eq!(ev_k, "event:security-triage:evt-12345");
    assert_ne!(ev_k, event_idempotency_key("other-agent", "evt-12345"));

    // Watch-folder key
    let mtime = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let wf1 = watch_folder_idempotency_key("file-bot", "C:/drop/a.csv", 1024, mtime);
    let wf2 = watch_folder_idempotency_key("file-bot", "C:/drop/a.csv", 1024, mtime);
    let wf_modified = watch_folder_idempotency_key("file-bot", "C:/drop/a.csv", 2048, mtime);
    assert_eq!(wf1, wf2);
    assert!(wf1.starts_with("sched:watch:file-bot:"));
    assert_ne!(wf1, wf_modified);
}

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
            content: "ok".to_string(),
            reasoning_text: None,
            already_committed: false,
            tool_executions: Vec::new(),
        })
    }
    async fn respond_permission(&self, _: &str, _: bool, _: &str, _: Option<String>) -> anyhow::Result<()> {
        Ok(())
    }
    async fn configure_session(&self, _: &str, _: Option<&str>, _: Option<&str>) -> anyhow::Result<()> {
        Ok(())
    }
    async fn respond_user_input(&self, _: &str, _: String, _: bool, _: bool) -> anyhow::Result<()> {
        Ok(())
    }
    async fn respond_tool_invocation(&self, _: &str, _: bool, _: String, _: Option<String>) -> anyhow::Result<()> {
        Ok(())
    }
    async fn cancel_session(&self, _: &str, _: Option<&str>) -> anyhow::Result<()> {
        Ok(())
    }
    async fn delete_session(&self, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn scheduler_idempotency_claim_and_mission_tracking_deduplicate() {
    let dir = std::env::temp_dir().join(format!("jarvis-sched-test-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(dir.join("agents/jarvis")).unwrap();
    fs::write(
        dir.join("agents/jarvis/AGENT.md"),
        "---\nid: jarvis\nname: Jarvis\nversion: 1.0.0\ndescription: Primary\nenabled: true\ntriggers:\n  - type: manual\n---\n\n# Jarvis\n",
    )
    .unwrap();

    let mut cfg = JarvisConfig::default();
    cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
    cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
    cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
    cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();

    let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
    let bus = Arc::new(EventBus::new(db.clone(), 3));
    let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
    let kb = Arc::new(KnowledgeBase::open(dir.join("knowledge")).unwrap());
    let agents = jarvis_core::agent::load_agents_from_dir(&dir.join("agents")).unwrap();
    let rt = Arc::new(AgentRuntime::new(
        cfg,
        db,
        bus,
        Arc::new(DummyHarness),
        mcp_store,
        kb,
        agents,
    ));

    let slot = DateTime::parse_from_rfc3339("2026-12-23T09:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let key = cron_slot_idempotency_key("jarvis", slot);

    // First claim succeeds; duplicate claim for the exact same slot is rejected
    assert!(claim_scheduler_slot(&rt, &key, "jarvis", "cron"));
    assert!(!claim_scheduler_slot(&rt, &key, "jarvis", "cron"));

    // Tracked Mission creation deduplicates cleanly on identical idempotency key
    let m_key = event_idempotency_key("jarvis", "evt-dedup-1");
    let first = ensure_scheduled_mission(
        &rt,
        "jarvis",
        "event_bus",
        &m_key,
        "Handle evt-dedup-1".to_string(),
        None,
    )
    .await
    .expect("first mission created");
    let second = ensure_scheduled_mission(
        &rt,
        "jarvis",
        "event_bus",
        &m_key,
        "Handle evt-dedup-1".to_string(),
        None,
    )
    .await
    .expect("second mission deduped");
    assert_eq!(first.0, second.0, "same idempotency key must return same mission id");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn scheduler_manager_implements_scheduler_port() {
    let dir = std::env::temp_dir().join(format!("jarvis-sched-port-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(dir.join("agents/cron-bot")).unwrap();
    fs::write(
        dir.join("agents/cron-bot/AGENT.md"),
        "---\nid: cron-bot\nname: Cron Bot\nversion: 1.0.0\ndescription: Cron test\nenabled: true\ntriggers:\n  - type: cron\n    expression: \"0 9 * * *\"\n---\n\n# Cron Bot\n",
    )
    .unwrap();
    let agents = jarvis_core::agent::load_agents_from_dir(&dir.join("agents")).unwrap();
    let cron_agent = agents.first().expect("loaded cron agent");

    let port: Arc<dyn crate::state::SchedulerPort> = Arc::new(SchedulerManager::new());
    port.reconcile();
    assert!(
        port.next_run_for_agent(cron_agent).is_some(),
        "SchedulerPort::next_run_for_agent must compute upcoming cron run"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn event_trigger_lag_catchup_reconciles_chronologically_and_deduplicates() {
    let dir = std::env::temp_dir().join(format!("jarvis-sched-lag-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let db = Database::open(&dir.join("jarvis.db")).unwrap();

    let t0 = DateTime::parse_from_rfc3339("2026-12-26T04:00:00Z")
        .unwrap()
        .with_timezone(&Utc);

    let make_event = |id: &str, topic: &str, created_at: DateTime<Utc>| {
        let mut evt = BusEvent::new(
            topic,
            EventKind::InboxEventReceived,
            None,
            None,
            None,
            CorrelationContext::root(),
            json!({ "event_id": id }),
        );
        evt.id = id.to_string();
        evt.created_at = created_at;
        evt
    };

    let old_evt = make_event("evt-old", "inbox.jira.created", t0 - ChronoDuration::seconds(10));
    let seen_evt = make_event("evt-seen", "inbox.jira.created", t0);
    let unrelated_evt = make_event(
        "evt-unrelated",
        "agent.coder.completed",
        t0 + ChronoDuration::seconds(1),
    );
    let missed_1 = make_event(
        "evt-missed-1",
        "inbox.jira.updated",
        t0 + ChronoDuration::seconds(2),
    );
    let missed_2 = make_event(
        "evt-missed-2",
        "inbox.jira.commented",
        t0 + ChronoDuration::seconds(3),
    );

    for evt in [&old_evt, &seen_evt, &unrelated_evt, &missed_1, &missed_2] {
        db.insert_event(evt).unwrap();
    }

    let mut cursor = EventTriggerCursor::new(t0);
    assert!(cursor.record_seen(&seen_evt));
    assert!(!cursor.record_seen(&seen_evt));

    // Reconcile after lag: only matching, unseen events at/after cutoff in chronological order
    let recovered = collect_lagged_events(&db, "inbox.jira.*", 12, &mut cursor).unwrap();
    let recovered_ids: Vec<&str> = recovered.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(recovered_ids, vec!["evt-missed-1", "evt-missed-2"]);

    // Subsequent reconcile or late broadcast delivery of already-reconciled events must deduplicate
    let second_pass = collect_lagged_events(&db, "inbox.jira.*", 12, &mut cursor).unwrap();
    assert!(second_pass.is_empty());
    assert!(!cursor.record_seen(&missed_1));
    assert!(!cursor.record_seen(&missed_2));

    // Verify bounded FIFO eviction on EventTriggerCursor
    let mut ring_cursor = EventTriggerCursor::new(t0);
    let first_ring_evt = make_event("ring-0", "inbox.jira.ping", t0);
    assert!(ring_cursor.record_seen(&first_ring_evt));
    for i in 1..=SEEN_EVENT_ID_CAP {
        let evt = make_event(
            &format!("ring-{i}"),
            "inbox.jira.ping",
            t0 + ChronoDuration::milliseconds(i as i64),
        );
        assert!(ring_cursor.record_seen(&evt));
    }
    // `ring-0` was evicted after pushing SEEN_EVENT_ID_CAP newer IDs, while the newest remains tracked
    let latest_ring_evt = make_event(
        &format!("ring-{SEEN_EVENT_ID_CAP}"),
        "inbox.jira.ping",
        t0 + ChronoDuration::milliseconds(SEEN_EVENT_ID_CAP as i64),
    );
    assert!(!ring_cursor.record_seen(&latest_ring_evt));
    assert!(ring_cursor.record_seen(&first_ring_evt));

    let _ = fs::remove_dir_all(&dir);
}
