use crate::bus::EventBus;
use crate::continuity::collector::{infer_scope_from_context, infer_zone_from_context, sanitize_text};
use crate::continuity::extractor::parse_llm_extraction_json;
use crate::continuity::ports::{
    ContinuityEventPublisher, ContinuityPort, ContinuityWikiPort,
};
use crate::continuity::service::DefaultContinuityEngine;
use crate::continuity::temporal;
use crate::db::Database;
use crate::wiki::KnowledgeBase;
use chrono::{Duration, Utc};
use jarvis_core::{
    ContextRequest, ContextZone, ContinuityQuery, ContinuitySignal, CreateTaskItem,
    InjectionProfile, MemoryCategory, MemoryConfig, MemoryStatus, MemoryVisibility,
    UpsertContinuityMemory,
};
use serde_json::json;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use uuid::Uuid;

struct TestHarness {
    db: Arc<Database>,
    kb: Arc<KnowledgeBase>,
    engine: DefaultContinuityEngine,
    db_path: PathBuf,
    kb_dir: PathBuf,
}

impl TestHarness {
    fn new(label: &str) -> Self {
        let suffix = Uuid::new_v4();
        let db_path = std::env::temp_dir().join(format!("jarvis-cont-{label}-{suffix}.db"));
        let kb_dir = std::env::temp_dir().join(format!("jarvis-cont-kb-{label}-{suffix}"));

        let db = Arc::new(Database::open(&db_path).expect("open temp sqlite db"));
        let bus = Arc::new(EventBus::with_redaction(Arc::clone(&db), 4, true));
        let kb = Arc::new(KnowledgeBase::open(kb_dir.clone()).expect("open temp kb"));

        let mut mem_cfg = MemoryConfig::default();
        mem_cfg.continuity.llm_extraction_enabled = false;
        let config = Arc::new(RwLock::new(mem_cfg));

        let engine = DefaultContinuityEngine::new_for_tests(
            Arc::clone(&db),
            bus as Arc<dyn ContinuityEventPublisher>,
            Arc::clone(&kb) as Arc<dyn ContinuityWikiPort>,
            config,
        );

        Self {
            db,
            kb,
            engine,
            db_path,
            kb_dir,
        }
    }
}

impl Drop for TestHarness {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.db_path);
        let _ = fs::remove_file(format!("{}-wal", self.db_path.display()));
        let _ = fs::remove_file(format!("{}-shm", self.db_path.display()));
        let _ = fs::remove_dir_all(&self.kb_dir);
    }
}

fn base_upsert(
    category: MemoryCategory,
    zone: ContextZone,
    scope: &str,
    visibility: MemoryVisibility,
    title: &str,
    content: &str,
) -> UpsertContinuityMemory {
    UpsertContinuityMemory {
        category,
        subtype: String::new(),
        zone,
        scope: scope.to_string(),
        visibility: Some(visibility),
        title: title.to_string(),
        content: content.to_string(),
        tags: Vec::new(),
        structured: None,
        pinned: Some(false),
        confidence: Some(0.85),
        salience: Some(0.75),
        due_at: None,
        source_kind: Some("test".to_string()),
        source_thread_id: None,
        source_run_id: None,
        source_mission_id: None,
        wiki_path: None,
        supersedes_id: None,
    }
}

fn base_ctx_req(prompt: &str, zone: ContextZone, profile: InjectionProfile) -> ContextRequest {
    ContextRequest {
        agent_id: "jarvis".to_string(),
        thread_id: None,
        run_id: None,
        mission_id: None,
        user_prompt: prompt.to_string(),
        working_directory: None,
        zone,
        allowed_zones: Vec::new(),
        allowed_scopes: Vec::new(),
        allowed_categories: Vec::new(),
        allowed_visibilities: Vec::new(),
        profile,
        budget_tokens: None,
        since_ts: None,
        dry_run: false,
    }
}

#[tokio::test]
async fn fts_entity_one_hop_and_temporal_urgency_scoring() {
    let h = TestHarness::new("scoring");
    let now = Utc::now();

    // 1. Direct FTS match memory
    let fts_mem = h
        .engine
        .remember(base_upsert(
            MemoryCategory::Semantic,
            ContextZone::Enterprise,
            "project:payments",
            MemoryVisibility::Workforce,
            "Stripe webhook retry backoff",
            "Payment webhook retries use exponential backoff capped at 60 seconds.",
        ))
        .await
        .expect("remember fts_mem");

    // 2. 1-hop entity linked memory (notice its text does NOT contain "PROJ-777", only linked via entity edge!)
    let linked_mem = h
        .engine
        .remember(base_upsert(
            MemoryCategory::Semantic,
            ContextZone::Enterprise,
            "project:payments",
            MemoryVisibility::Workforce,
            "Ledger reconciliation invariant",
            "Nightly balance check requires idempotent settlement batches.",
        ))
        .await
        .expect("remember linked_mem");

    let ent = h
        .db
        .upsert_continuity_entity(
            "proj-777",
            "ticket",
            "PROJ-777",
            &["proj-777".to_string()],
            ContextZone::Enterprise,
            "project:payments",
            "Settlement incident ticket",
        )
        .expect("upsert entity");
    h.db
        .add_continuity_edge("memory", &linked_mem.id, "about", "entity", &ent.id, 1.0)
        .expect("link entity");

    // 3. Urgent overdue open loop vs non-urgent distant open loop
    let mut urgent_goal = base_upsert(
        MemoryCategory::Goal,
        ContextZone::Enterprise,
        "project:payments",
        MemoryVisibility::Orchestrator,
        "Follow up with security on PROJ-777 signoff",
        "Waiting on final approval before Friday cutover.",
    );
    urgent_goal.subtype = "open_loop".to_string();
    urgent_goal.due_at = Some(now - Duration::hours(4)); // Overdue!
    let urgent_saved = h.engine.remember(urgent_goal).await.expect("remember urgent");

    let mut later_goal = base_upsert(
        MemoryCategory::Goal,
        ContextZone::Enterprise,
        "project:payments",
        MemoryVisibility::Orchestrator,
        "Archive old Q1 logs",
        "Low priority log cleanup next quarter.",
    );
    later_goal.subtype = "open_loop".to_string();
    later_goal.due_at = Some(now + Duration::days(30));
    let later_saved = h.engine.remember(later_goal).await.expect("remember later");

    let resolved = h
        .engine
        .resolve_context(&base_ctx_req(
            "Check webhook retry backoff and status of PROJ-777",
            ContextZone::Enterprise,
            InjectionProfile::OrchestratorFull,
        ))
        .await
        .expect("resolve_context");

    // FTS memory should have positive fts_score
    let fts_hit = resolved
        .memories
        .iter()
        .find(|m| m.memory.id == fts_mem.id)
        .expect("fts_mem present");
    assert!(fts_hit.fts_score > 0.0, "expected fts_score > 0");

    // 1-hop entity memory should be surfaced with entity_score > 0 and matched entity name
    let ent_hit = resolved
        .memories
        .iter()
        .find(|m| m.memory.id == linked_mem.id)
        .expect("1-hop entity-linked memory present");
    assert!(ent_hit.entity_score > 0.0, "expected entity_score > 0");
    assert!(ent_hit.matched_entities.iter().any(|n| n == "PROJ-777"));

    // Urgent overdue open loop should outscore distant goal
    let urgent_scored = resolved
        .open_loops
        .iter()
        .find(|g| g.memory.id == urgent_saved.id)
        .expect("urgent open loop present");
    let later_scored = resolved
        .open_loops
        .iter()
        .find(|g| g.memory.id == later_saved.id)
        .expect("later open loop present");
    assert!(
        urgent_scored.urgency_score > later_scored.urgency_score,
        "overdue loop urgency ({}) should exceed distant loop ({})",
        urgent_scored.urgency_score,
        later_scored.urgency_score
    );
    assert!(urgent_scored.score > later_scored.score);

    // Temporal decay check: pinned/identity stays high while old episodic decays
    let mut old_ep = fts_mem.clone();
    old_ep.category = MemoryCategory::Episodic;
    old_ep.observed_at = now - Duration::days(60);
    old_ep.updated_at = now - Duration::days(60);
    old_ep.pinned = false;
    let mut old_id = old_ep.clone();
    old_id.category = MemoryCategory::Identity;
    assert!(temporal::recency_score(&old_id, now) > temporal::recency_score(&old_ep, now));
    old_ep.pinned = true;
    assert_eq!(temporal::recency_score(&old_ep, now), 1.0);
}

#[tokio::test]
async fn bitemporal_supersession_excludes_old_decision_but_preserves_history() {
    let h = TestHarness::new("supersession");

    // First decision ingested
    let out1 = h
        .engine
        .ingest_signal(ContinuitySignal {
            event_id: "evt-dec-1".to_string(),
            source_kind: "turn".to_string(),
            agent_id: Some("jarvis".to_string()),
            thread_id: Some("t-1".to_string()),
            run_id: Some("r-1".to_string()),
            mission_id: None,
            zone: ContextZone::Enterprise,
            scope: "project:billing".to_string(),
            title: None,
            text: "We decided to use PostgreSQL for the billing ledger storage.".to_string(),
            metadata: json!({}),
            occurred_at: Utc::now(),
        })
        .await
        .expect("ingest decision 1");
    assert_eq!(out1.memories_created, 1);

    let initial_mems = h
        .engine
        .list_memories(&ContinuityQuery {
            zones: vec![ContextZone::Enterprise],
            scopes: vec!["project:billing".to_string()],
            ..Default::default()
        })
        .await
        .expect("list initial");
    assert_eq!(initial_mems.len(), 1);
    let old_id = initial_mems[0].id.clone();

    // Contradicting / superseding decision ingested later
    let out2 = h
        .engine
        .ingest_signal(ContinuitySignal {
            event_id: "evt-dec-2".to_string(),
            source_kind: "turn".to_string(),
            agent_id: Some("jarvis".to_string()),
            thread_id: Some("t-2".to_string()),
            run_id: Some("r-2".to_string()),
            mission_id: None,
            zone: ContextZone::Enterprise,
            scope: "project:billing".to_string(),
            title: None,
            text: "We decided to use SQLite WAL for billing ledger storage instead of PostgreSQL."
                .to_string(),
            metadata: json!({}),
            occurred_at: Utc::now(),
        })
        .await
        .expect("ingest decision 2");
    assert_eq!(out2.memories_created, 1);
    assert_eq!(out2.memories_superseded, 1);

    // Old decision is preserved in DB with status=superseded, valid_to set, superseded_by_id pointing to new
    let old_after = h
        .db
        .get_continuity_memory(&old_id)
        .expect("get old")
        .expect("old memory preserved in db");
    assert_eq!(old_after.status, MemoryStatus::Superseded);
    assert!(old_after.valid_to.is_some());
    let new_id = old_after
        .superseded_by_id
        .clone()
        .expect("superseded_by_id set");
    assert_ne!(new_id, old_id);

    // Active resolution excludes superseded old decision and returns only the new one
    let resolved = h
        .engine
        .resolve_context(&base_ctx_req(
            "What database are we using for billing ledger storage?",
            ContextZone::Enterprise,
            InjectionProfile::OrchestratorFull,
        ))
        .await
        .expect("resolve_context");
    assert!(
        resolved.memories.iter().all(|m| m.memory.id != old_id),
        "superseded memory must not appear in active resolution"
    );
    assert!(
        resolved.memories.iter().any(|m| m.memory.id == new_id),
        "new superseding memory must appear in active resolution"
    );
}

#[tokio::test]
async fn secret_redaction_blocks_credentials_and_scrubs_mixed_text() {
    let h = TestHarness::new("secrets");

    // 1. Pure credential remember attempts must be rejected
    let err_pw = h
        .engine
        .remember(base_upsert(
            MemoryCategory::Semantic,
            ContextZone::Global,
            "global",
            MemoryVisibility::Orchestrator,
            "Database password",
            "My password is SuperSecretPassword999!",
        ))
        .await;
    assert!(err_pw.is_err(), "pure password memory must be blocked");

    let err_key = h
        .engine
        .remember(base_upsert(
            MemoryCategory::Semantic,
            ContextZone::Global,
            "global",
            MemoryVisibility::Orchestrator,
            "OpenAI API key",
            "sk-proj-secret1234567890abcdef",
        ))
        .await;
    assert!(err_key.is_err(), "pure API key memory must be blocked");

    // 2. Pure secret signal must produce zero stored memories
    let sig_secret = h
        .engine
        .ingest_signal(ContinuitySignal {
            event_id: "evt-secret-only".to_string(),
            source_kind: "turn".to_string(),
            agent_id: Some("jarvis".to_string()),
            thread_id: None,
            run_id: None,
            mission_id: None,
            zone: ContextZone::Global,
            scope: "global".to_string(),
            title: None,
            text: "Remember that my api_key=ghp_1234567890abcdef123456".to_string(),
            metadata: json!({}),
            occurred_at: Utc::now(),
        })
        .await
        .expect("ingest secret signal");
    assert_eq!(sig_secret.memories_created, 0);

    // 3. Mixed architectural note containing bearer token & inline key gets scrubbed cleanly
    let mixed = h
        .engine
        .remember(base_upsert(
            MemoryCategory::Procedural,
            ContextZone::Enterprise,
            "project:auth",
            MemoryVisibility::Workforce,
            "Auth smoke test procedure",
            "When deploying auth-service run curl with Authorization: Bearer my.secret.jwt99 and api_key=sk-ant-1234567890 against staging.",
        ))
        .await
        .expect("mixed architectural note should be scrubbed and stored");
    assert!(!mixed.content.contains("my.secret.jwt99"));
    assert!(!mixed.content.contains("sk-ant-1234567890"));
    assert!(mixed.content.contains("[REDACTED]"));

    // 4. Direct sanitizer checks for URI credentials and PEM keys
    let uri = sanitize_text("postgres://admin:hunter2@db.internal:5432/prod");
    assert!(!uri.contains("hunter2"));
    assert!(uri.contains("[REDACTED]"));
    let pem = sanitize_text("-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAK\n-----END RSA PRIVATE KEY-----");
    assert!(!pem.contains("MIIEowIBAAK"));
    assert!(pem.contains("[REDACTED]"));
}

#[tokio::test]
async fn zone_isolation_and_swarm_worker_minimal_isolation() {
    let h = TestHarness::new("isolation");

    let ent_workforce = h
        .engine
        .remember(base_upsert(
            MemoryCategory::Semantic,
            ContextZone::Enterprise,
            "project:core-api",
            MemoryVisibility::Workforce,
            "Enterprise gRPC convention",
            "All internal microservices expose gRPC health checks on port 9090.",
        ))
        .await
        .expect("ent_workforce");

    let ent_orchestrator = h
        .engine
        .remember(base_upsert(
            MemoryCategory::Semantic,
            ContextZone::Enterprise,
            "project:core-api",
            MemoryVisibility::Orchestrator,
            "Executive compensation review",
            "Confidential executive review notes for Q4 calibration.",
        ))
        .await
        .expect("ent_orchestrator");

    let personal_mem = h
        .engine
        .remember(base_upsert(
            MemoryCategory::Identity,
            ContextZone::Personal,
            "global",
            MemoryVisibility::Workforce,
            "Family dentist appointment",
            "Personal dentist appointment at 4pm next Tuesday.",
        ))
        .await
        .expect("personal_mem");

    let ent_goal = h
        .engine
        .remember(base_upsert(
            MemoryCategory::Goal,
            ContextZone::Enterprise,
            "project:core-api",
            MemoryVisibility::Workforce,
            "Prepare board slide deck",
            "Need to finalize Q3 board deck.",
        ))
        .await
        .expect("ent_goal");

    // 1. Enterprise context NEVER sees Personal memories
    let mut ent_req = base_ctx_req(
        "microservices dentist board review",
        ContextZone::Enterprise,
        InjectionProfile::OrchestratorFull,
    );
    ent_req.allowed_zones = vec![
        ContextZone::Global,
        ContextZone::Enterprise,
        ContextZone::Personal,
    ];
    let ent_resolved = h.engine.resolve_context(&ent_req).await.expect("ent resolve");
    assert!(ent_resolved.memories.iter().any(|m| m.memory.id == ent_workforce.id));
    assert!(
        ent_resolved.memories.iter().all(|m| m.memory.id != personal_mem.id),
        "Enterprise resolution leaked a Personal memory"
    );

    // 2. Personal context NEVER sees Enterprise memories
    let pers_resolved = h
        .engine
        .resolve_context(&base_ctx_req(
            "microservices dentist board review",
            ContextZone::Personal,
            InjectionProfile::OrchestratorFull,
        ))
        .await
        .expect("pers resolve");
    assert!(pers_resolved.memories.iter().any(|m| m.memory.id == personal_mem.id));
    assert!(
        pers_resolved.memories.iter().all(|m| m.memory.id != ent_workforce.id),
        "Personal resolution leaked an Enterprise memory"
    );

    // 3. SwarmWorkerMinimal NEVER sees Personal, Orchestrator-only, or Goal/Identity memories
    let mut swarm_req = base_ctx_req(
        "microservices dentist compensation board",
        ContextZone::Enterprise,
        InjectionProfile::SwarmWorkerMinimal,
    );
    // Even if caller mistakenly passes broad allowed_zones / allowed_visibilities, engine enforces isolation!
    swarm_req.allowed_zones = vec![ContextZone::Enterprise, ContextZone::Personal];
    swarm_req.allowed_visibilities = vec![MemoryVisibility::Orchestrator, MemoryVisibility::Workforce];

    let swarm_resolved = h.engine.resolve_context(&swarm_req).await.expect("swarm resolve");
    assert!(swarm_resolved.memories.iter().any(|m| m.memory.id == ent_workforce.id));
    assert!(swarm_resolved.memories.iter().all(|m| m.memory.id != personal_mem.id));
    assert!(swarm_resolved.memories.iter().all(|m| m.memory.id != ent_orchestrator.id));
    assert!(swarm_resolved.open_loops.is_empty());
    assert!(swarm_resolved.memories.iter().all(|m| m.memory.id != ent_goal.id));

    let swarm_rendered = h.engine.render_injection(
        &swarm_resolved,
        InjectionProfile::SwarmWorkerMinimal,
        300,
    );
    assert!(!swarm_rendered.prompt_block.contains("dentist"));
    assert!(!swarm_rendered.prompt_block.contains("compensation"));
    assert!(swarm_rendered.prompt_block.contains("gRPC"));
}

#[tokio::test]
async fn token_budget_truncation_across_all_five_profiles() {
    let h = TestHarness::new("budgets");

    // Empty DB must produce zero-noise empty injection
    let empty_inj = h
        .engine
        .prepare_injection(&base_ctx_req(
            "Hello",
            ContextZone::Global,
            InjectionProfile::OrchestratorFull,
        ))
        .await
        .expect("empty prepare");
    assert!(
        empty_inj.prompt_block.is_empty(),
        "empty store should render empty prompt block"
    );
    assert_eq!(empty_inj.token_estimate, 0);

    // Populate plenty of memories + a live task + snapshots
    for i in 0..20 {
        let cat = match i % 5 {
            0 => MemoryCategory::Identity,
            1 => MemoryCategory::Semantic,
            2 => MemoryCategory::Procedural,
            3 => MemoryCategory::Episodic,
            _ => MemoryCategory::Goal,
        };
        let mut up = base_upsert(
            cat,
            ContextZone::Enterprise,
            "project:alpha",
            MemoryVisibility::Workforce,
            &format!("Alpha architecture note #{i}"),
            &format!("Detailed operational guidance and architectural constraints for component #{i} spanning services and queues."),
        );
        up.salience = Some(0.85);
        h.engine.remember(up).await.expect("remember");
    }
    let _ = h.db.create_task(&CreateTaskItem {
        title: "Ship release notes".to_string(),
        due_at: Some((Utc::now() - Duration::hours(2)).to_rfc3339()),
        ..Default::default()
    });
    let _ = h.engine.run_maintenance_tick(false).await.expect("maintenance");

    let cases = [
        (InjectionProfile::OrchestratorFull, 140usize),
        (InjectionProfile::OrchestratorDelta, 90usize),
        (InjectionProfile::SpecialistScoped, 110usize),
        (InjectionProfile::SwarmWorkerMinimal, 80usize),
        (InjectionProfile::SpokenExecutive, 75usize),
    ];

    for (profile, budget) in cases {
        let mut req = base_ctx_req("alpha architecture queues", ContextZone::Enterprise, profile);
        req.budget_tokens = Some(budget);
        req.dry_run = true;
        if profile == InjectionProfile::OrchestratorDelta {
            req.since_ts = Some(Utc::now() - Duration::minutes(10));
        }
        let inj = h.engine.prepare_injection(&req).await.expect("prepare");
        assert!(
            !inj.prompt_block.is_empty(),
            "profile {:?} should emit content when memories exist",
            profile
        );
        assert!(
            inj.token_estimate <= budget,
            "profile {:?} exceeded budget: {} > {}",
            profile,
            inj.token_estimate,
            budget
        );
    }

    // Delta with future since_ts and non-matching prompt produces minimal/urgent-only output
    let mut future_delta = base_ctx_req(
        "zzzz_unmatched_query",
        ContextZone::Personal,
        InjectionProfile::OrchestratorDelta,
    );
    future_delta.since_ts = Some(Utc::now() + Duration::hours(1));
    future_delta.dry_run = true;
    // Remove live task check by verifying future_delta respects since_ts on snapshots
    let resolved_delta = h.engine.resolve_context(&future_delta).await.expect("resolve");
    assert!(resolved_delta.snapshots.is_empty());
}

#[tokio::test]
async fn multi_turn_lifecycle_ingest_resolve_and_close_open_loop() {
    let h = TestHarness::new("lifecycle");

    // Turn 1: User states a decision and an open loop
    let ingest = h
        .engine
        .ingest_signal(ContinuitySignal {
            event_id: "evt-turn-1".to_string(),
            source_kind: "turn".to_string(),
            agent_id: Some("jarvis".to_string()),
            thread_id: Some("thread-alpha".to_string()),
            run_id: Some("run-1".to_string()),
            mission_id: None,
            zone: ContextZone::Enterprise,
            scope: "project:jarvis".to_string(),
            title: None,
            text: "We decided to adopt SQLite FTS5 for local search. Waiting on @alice to review PR #42 before merging."
                .to_string(),
            metadata: json!({}),
            occurred_at: Utc::now(),
        })
        .await
        .expect("ingest turn 1");
    assert!(ingest.memories_created >= 2);
    assert!(!ingest.deduped);

    // Idempotent duplicate signal must be deduped
    let dup = h
        .engine
        .ingest_signal(ContinuitySignal {
            event_id: "evt-turn-1".to_string(),
            source_kind: "turn".to_string(),
            agent_id: Some("jarvis".to_string()),
            thread_id: Some("thread-alpha".to_string()),
            run_id: Some("run-1".to_string()),
            mission_id: None,
            zone: ContextZone::Enterprise,
            scope: "project:jarvis".to_string(),
            title: None,
            text: "We decided to adopt SQLite FTS5 for local search.".to_string(),
            metadata: json!({}),
            occurred_at: Utc::now(),
        })
        .await
        .expect("ingest duplicate");
    assert!(dup.deduped);

    // Turn 2 (brand new thread): prepare_injection surfaces both decision & open loop and records provenance
    let mut turn2_req = base_ctx_req(
        "What is the status of PR #42 and local search?",
        ContextZone::Enterprise,
        InjectionProfile::OrchestratorFull,
    );
    turn2_req.thread_id = Some("thread-beta".to_string());
    turn2_req.run_id = Some("run-2".to_string());

    let inj = h
        .engine
        .prepare_injection(&turn2_req)
        .await
        .expect("prepare turn 2");
    assert!(inj.prompt_block.contains("SQLite FTS5"));
    assert!(inj.prompt_block.contains("PR #42"));
    assert!(inj.provenance_id.is_some());

    let prov = h
        .engine
        .list_run_provenance("run-2")
        .await
        .expect("list provenance");
    assert_eq!(prov.len(), 1);
    assert!(!prov[0].memory_ids.is_empty());

    // Resolve the open loop
    let loops = h
        .engine
        .list_open_loops(Some(ContextZone::Enterprise), false)
        .await
        .expect("list open loops");
    assert_eq!(loops.len(), 1);
    let loop_id = loops[0].id.clone();

    let resolved_loop = h
        .engine
        .resolve_open_loop(&loop_id, Some("Alice approved and PR #42 merged"))
        .await
        .expect("resolve open loop")
        .expect("loop existed");
    assert_eq!(resolved_loop.status, MemoryStatus::Resolved);

    // Subsequent resolution drops it from active open loops
    let after_loops = h
        .engine
        .list_open_loops(Some(ContextZone::Enterprise), false)
        .await
        .expect("list open loops after");
    assert!(after_loops.is_empty());

    let after_ctx = h
        .engine
        .resolve_context(&turn2_req)
        .await
        .expect("resolve after close");
    assert!(after_ctx.open_loops.iter().all(|g| g.memory.id != loop_id));
}

#[tokio::test]
async fn wiki_sync_projection_creates_frontmatter_wikilinks_and_is_idempotent() {
    let h = TestHarness::new("wikisync");

    let mut global_dec = base_upsert(
        MemoryCategory::Episodic,
        ContextZone::Global,
        "global",
        MemoryVisibility::Workforce,
        "Standardize on Rust workspace",
        "Keep core DTOs in jarvis-core and daemon services in jarvisd.",
    );
    global_dec.salience = Some(0.92);
    let saved_global = h.engine.remember(global_dec).await.expect("remember global");

    let mut proj_dec = base_upsert(
        MemoryCategory::Semantic,
        ContextZone::Enterprise,
        "project:jarvis",
        MemoryVisibility::Workforce,
        "Continuity Engine is SDK-independent",
        "All continuity storage, resolution, and extraction run natively in Rust without Copilot SDK.",
    );
    proj_dec.salience = Some(0.90);
    let saved_proj = h.engine.remember(proj_dec).await.expect("remember proj");

    let report1 = h
        .engine
        .run_maintenance_tick(true)
        .await
        .expect("maintenance tick 1");
    assert!(report1.snapshots_refreshed >= 1);
    assert_eq!(report1.wiki_pages_synced, 2);

    let brief_page = h
        .kb
        .read_page("wiki/syntheses/continuity-brief.md")
        .expect("read continuity-brief.md");
    assert!(brief_page.content.starts_with("---\n"));
    assert!(brief_page.content.contains("[[projects/jarvis-continuity"));
    assert!(brief_page.content.contains("Standardize on Rust workspace"));

    let proj_page = h
        .kb
        .read_page("wiki/projects/jarvis-continuity.md")
        .expect("read jarvis-continuity.md");
    assert!(proj_page.content.starts_with("---\n"));
    assert!(proj_page.content.contains("[[syntheses/continuity-brief"));
    assert!(proj_page.content.contains("Continuity Engine is SDK-independent"));

    // wiki_path updated on synced records
    let updated_global = h
        .db
        .get_continuity_memory(&saved_global.id)
        .expect("get global")
        .expect("exists");
    assert_eq!(
        updated_global.wiki_path.as_deref(),
        Some("wiki/syntheses/continuity-brief.md")
    );
    let updated_proj = h
        .db
        .get_continuity_memory(&saved_proj.id)
        .expect("get proj")
        .expect("exists");
    assert_eq!(
        updated_proj.wiki_path.as_deref(),
        Some("wiki/projects/jarvis-continuity.md")
    );

    // Second maintenance tick must be idempotent (0 rewritten wiki pages)
    let report2 = h
        .engine
        .run_maintenance_tick(true)
        .await
        .expect("maintenance tick 2");
    assert_eq!(report2.wiki_pages_synced, 0);
}

#[tokio::test]
async fn resolution_latency_benchmark_on_500_plus_memories() {
    let h = TestHarness::new("latency");

    // Seed 520 memories across categories and scopes directly via DB for fast setup
    for i in 0..520 {
        let cat = match i % 5 {
            0 => MemoryCategory::Semantic,
            1 => MemoryCategory::Episodic,
            2 => MemoryCategory::Procedural,
            3 => MemoryCategory::Goal,
            _ => MemoryCategory::Identity,
        };
        let scope = if i % 4 == 0 {
            "project:jarvis"
        } else {
            "global"
        };
        let mut up = base_upsert(
            cat,
            ContextZone::Enterprise,
            scope,
            MemoryVisibility::Workforce,
            &format!("Telemetry pipeline note #{i}"),
            &format!("Service worker #{i} emits structured metrics to local collector ring buffer."),
        );
        up.salience = Some(0.5 + ((i % 40) as f32) * 0.01);
        h.db.insert_continuity_memory(&up).expect("seed memory");
    }

    // Add a distinctive target needle memory
    let mut needle = base_upsert(
        MemoryCategory::Semantic,
        ContextZone::Enterprise,
        "project:jarvis",
        MemoryVisibility::Workforce,
        "Quantum flux capacitor calibration",
        "Calibrate the quantum flux capacitor at exactly 1.21 gigawatts before deployment.",
    );
    needle.salience = Some(0.95);
    let needle_saved = h.db.insert_continuity_memory(&needle).expect("seed needle");

    let mut req = base_ctx_req(
        "How do we calibrate the quantum flux capacitor?",
        ContextZone::Enterprise,
        InjectionProfile::OrchestratorFull,
    );
    req.working_directory = Some("D:\\Github\\Jarvis".to_string());

    let started = std::time::Instant::now();
    let resolved = h.engine.resolve_context(&req).await.expect("resolve 520");
    let elapsed_ms = started.elapsed().as_millis();

    assert!(
        elapsed_ms < 100,
        "hot-path resolution on 520+ memories took {elapsed_ms}ms (expected < 100ms)"
    );
    assert_eq!(
        resolved.memories.first().map(|m| m.memory.id.as_str()),
        Some(needle_saved.id.as_str()),
        "exact FTS5 needle should rank #1"
    );
}

#[test]
fn zone_scope_inference_and_llm_json_parser_work_cleanly() {
    assert_eq!(
        infer_zone_from_context(Some("D:\\corp\\billing-service"), None, "global"),
        ContextZone::Enterprise
    );
    assert_eq!(
        infer_zone_from_context(Some("/Users/me/personal/journal"), None, "enterprise"),
        ContextZone::Personal
    );
    assert_eq!(
        infer_zone_from_context(None, Some("enterprise:ops"), "personal"),
        ContextZone::Enterprise
    );
    assert_eq!(
        infer_zone_from_context(None, None, "enterprise"),
        ContextZone::Enterprise
    );

    assert_eq!(
        infer_scope_from_context(Some("D:\\Github\\Jarvis"), &json!({})),
        "project:jarvis"
    );
    assert_eq!(
        infer_scope_from_context(None, &json!({ "repo": "acme/payments-api" })),
        "project:acme-payments-api"
    );

    let fenced = r#"```json
    {
      "memories": [
        {
          "category": "episodic",
          "subtype": "decision",
          "title": "Use Axum for daemon HTTP API",
          "content": "Team standardized on Axum 0.7 for jarvisd REST endpoints.",
          "tags": ["rust", "axum"],
          "confidence": 0.9,
          "salience": 0.85
        },
        {
          "category": "semantic",
          "subtype": "fact",
          "title": "Secret key",
          "content": "api_key=sk-proj-secret1234567890"
        }
      ],
      "entities": [
        { "kind": "project", "name": "Jarvis", "aliases": ["jarvisd"], "summary": "Personal AI daemon" }
      ],
      "resolved_loop_titles": ["Finalize HTTP router choice"]
    }
    ```"#;

    let parsed = parse_llm_extraction_json(fenced).expect("parse fenced json");
    assert_eq!(parsed.memories.len(), 1, "secret-only LLM memory must be dropped");
    assert_eq!(parsed.memories[0].title, "Use Axum for daemon HTTP API");
    assert_eq!(parsed.entities.len(), 1);
    assert_eq!(parsed.resolved_loop_titles, vec!["Finalize HTTP router choice"]);

    assert!(parse_llm_extraction_json("not json at all").is_err());
}

#[tokio::test]
async fn continuity_engine_operates_with_in_memory_mock_ports() {
    use crate::continuity::ports::ContinuityLlmPort;
    use anyhow::Result;
    use async_trait::async_trait;
    use jarvis_core::BusEvent;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct MockEvents {
        published: Mutex<Vec<String>>,
    }
    impl ContinuityEventPublisher for MockEvents {
        fn publish(&self, event: BusEvent) -> Result<()> {
            self.published.lock().expect("lock").push(event.topic);
            Ok(())
        }
    }

    #[derive(Default)]
    struct MockWiki {
        pages: Mutex<HashMap<String, String>>,
    }
    impl ContinuityWikiPort for MockWiki {
        fn read_page_content(&self, rel_path: &str) -> Result<Option<String>> {
            Ok(self.pages.lock().expect("lock").get(rel_path).cloned())
        }
        fn write_page(&self, rel_path: &str, content: &str, _log_note: Option<&str>) -> Result<()> {
            self.pages
                .lock()
                .expect("lock")
                .insert(rel_path.to_string(), content.to_string());
            Ok(())
        }
    }

    struct MockLlm {
        response: String,
    }
    #[async_trait]
    impl ContinuityLlmPort for MockLlm {
        fn is_available(&self) -> bool {
            true
        }
        async fn complete_utility(
            &self,
            _system_prompt: &str,
            _user_prompt: &str,
        ) -> Result<Option<String>> {
            Ok(Some(self.response.clone()))
        }
    }

    let suffix = Uuid::new_v4();
    let db_path = std::env::temp_dir().join(format!("jarvis-cont-mock-{suffix}.db"));
    let db = Arc::new(Database::open(&db_path).expect("open temp sqlite db"));

    let events = Arc::new(MockEvents::default());
    let wiki = Arc::new(MockWiki::default());
    let llm = Arc::new(MockLlm {
        response: r#"{
            "memories": [{
                "category": "semantic",
                "subtype": "fact",
                "title": "Mock LLM extracted architecture fact",
                "content": "Continuity engine uses narrow ports for bus, wiki, and LLM.",
                "tags": ["architecture", "ports"],
                "confidence": 0.9,
                "salience": 0.9
            }],
            "entities": [],
            "resolved_loop_titles": []
        }"#
        .to_string(),
    });

    let mut mem_cfg = MemoryConfig::default();
    mem_cfg.continuity.llm_extraction_enabled = true;
    mem_cfg.continuity.wiki_sync_enabled = true;
    let config = Arc::new(RwLock::new(mem_cfg));

    let engine = DefaultContinuityEngine::new(
        Arc::clone(&db),
        Arc::clone(&events) as Arc<dyn ContinuityEventPublisher>,
        Arc::clone(&wiki) as Arc<dyn ContinuityWikiPort>,
        llm as Arc<dyn ContinuityLlmPort>,
        config,
    );

    let outcome = engine
        .ingest_signal(ContinuitySignal {
            event_id: "evt-mock-port-1".to_string(),
            source_kind: "turn".to_string(),
            agent_id: Some("jarvis".to_string()),
            thread_id: Some("t-mock".to_string()),
            run_id: Some("r-mock".to_string()),
            mission_id: None,
            zone: ContextZone::Enterprise,
            scope: "project:jarvis".to_string(),
            title: None,
            text: "Architecture discussion about narrow dependency inversion ports in jarvisd."
                .to_string(),
            metadata: json!({}),
            occurred_at: Utc::now(),
        })
        .await
        .expect("ingest with mock llm");
    assert!(outcome.used_llm);
    assert_eq!(outcome.memories_created, 1);

    let report = engine
        .run_maintenance_tick(true)
        .await
        .expect("maintenance with mock wiki");
    assert!(report.wiki_pages_synced >= 1);

    let published_topics = events.published.lock().expect("lock").clone();
    assert!(published_topics.contains(&"continuity.signal.ingested".to_string()));
    assert!(published_topics.contains(&"continuity.memory.updated".to_string()));
    assert!(published_topics.contains(&"continuity.snapshot.refreshed".to_string()));

    let written_pages = wiki.pages.lock().expect("lock");
    assert!(written_pages.contains_key("wiki/syntheses/continuity-brief.md"));

    drop(written_pages);
    drop(engine);
    drop(db);
    let _ = fs::remove_file(&db_path);
    let _ = fs::remove_file(format!("{}-wal", db_path.display()));
    let _ = fs::remove_file(format!("{}-shm", db_path.display()));
}

#[tokio::test]
async fn identity_snapshots_are_zone_partitioned_and_never_leak_personal_into_enterprise() {
    use crate::continuity::summarizer::refresh_snapshots;

    let h = TestHarness::new("identity-zone-iso");
    let cfg = jarvis_core::ContinuityConfig {
        llm_extraction_enabled: false,
        ..Default::default()
    };

    // Seed a legacy cross-zone `identity:core` row to verify resolver ignores it and refresh deletes it.
    h.db.upsert_continuity_snapshot(
        "identity:core",
        ContextZone::Global,
        "global",
        "LEGACY_MIXED_SECRET_PERSONAL_DIARY",
        10,
        None,
    )
    .expect("seed legacy identity:core");

    // Insert Personal Identity + Personal pinned Procedural memories
    h.engine
        .remember(base_upsert(
            MemoryCategory::Identity,
            ContextZone::Personal,
            "global",
            MemoryVisibility::Orchestrator,
            "Personal medical preference",
            "PERSONAL_IDENTITY_SECRET: prefers Dr. Patel for family checkups.",
        ))
        .await
        .expect("personal identity");

    let mut personal_proc = base_upsert(
        MemoryCategory::Procedural,
        ContextZone::Personal,
        "global",
        MemoryVisibility::Orchestrator,
        "Personal tax filing rule",
        "PERSONAL_PINNED_RULE: always archive home receipts under Tax2026.",
    );
    personal_proc.pinned = Some(true);
    h.engine
        .remember(personal_proc)
        .await
        .expect("personal procedural");

    // Insert Enterprise Identity + Global Identity memories to verify legitimate snapshots still load
    h.engine
        .remember(base_upsert(
            MemoryCategory::Identity,
            ContextZone::Enterprise,
            "global",
            MemoryVisibility::Workforce,
            "Enterprise code review style",
            "ENTERPRISE_IDENTITY_MARKER: prefer concise RFC bullets.",
        ))
        .await
        .expect("enterprise identity");

    h.engine
        .remember(base_upsert(
            MemoryCategory::Identity,
            ContextZone::Global,
            "global",
            MemoryVisibility::Workforce,
            "Global timezone",
            "GLOBAL_IDENTITY_MARKER: default display timezone is UTC.",
        ))
        .await
        .expect("global identity");

    // Even before refresh_snapshots, resolver must ignore the legacy mixed `identity:core` row
    let mut pre_req = base_ctx_req(
        "review enterprise preferences",
        ContextZone::Enterprise,
        InjectionProfile::OrchestratorFull,
    );
    pre_req.allowed_zones = vec![ContextZone::Enterprise, ContextZone::Global];
    let pre_resolved = h
        .engine
        .resolve_context(&pre_req)
        .await
        .expect("pre-refresh resolve");
    assert!(
        pre_resolved
            .snapshots
            .iter()
            .all(|s| !s.content_md.contains("LEGACY_MIXED_SECRET_PERSONAL_DIARY")),
        "legacy unpartitioned identity:core must never be loaded"
    );

    refresh_snapshots(&h.db, None, &cfg)
        .await
        .expect("refresh snapshots");

    // Legacy row must be deleted, and per-zone snapshots created
    assert!(
        h.db.get_continuity_snapshot("identity:core")
            .expect("get legacy")
            .is_none(),
        "legacy identity:core snapshot should be deleted"
    );
    assert!(h
        .db
        .get_continuity_snapshot("identity:core:personal")
        .expect("get personal")
        .is_some());
    assert!(h
        .db
        .get_continuity_snapshot("identity:core:enterprise")
        .expect("get enterprise")
        .is_some());
    assert!(h
        .db
        .get_continuity_snapshot("identity:core:global")
        .expect("get global")
        .is_some());

    // Resolve + render for Enterprise session
    let mut ent_req = base_ctx_req(
        "Check my standing preferences and rules",
        ContextZone::Enterprise,
        InjectionProfile::OrchestratorFull,
    );
    ent_req.allowed_zones = vec![ContextZone::Enterprise, ContextZone::Global];
    ent_req.dry_run = true;

    let resolved = h
        .engine
        .resolve_context(&ent_req)
        .await
        .expect("resolve enterprise");
    let rendered = h
        .engine
        .render_injection(&resolved, InjectionProfile::OrchestratorFull, 2000);

    for snap in &resolved.snapshots {
        assert_ne!(snap.zone, ContextZone::Personal);
        assert_ne!(snap.snapshot_key, "identity:core:personal");
        assert!(!snap.content_md.contains("PERSONAL_IDENTITY_SECRET"));
        assert!(!snap.content_md.contains("PERSONAL_PINNED_RULE"));
    }
    assert!(!rendered.prompt_block.contains("PERSONAL_IDENTITY_SECRET"));
    assert!(!rendered.prompt_block.contains("PERSONAL_PINNED_RULE"));
    assert!(rendered.prompt_block.contains("ENTERPRISE_IDENTITY_MARKER"));
    assert!(rendered.prompt_block.contains("GLOBAL_IDENTITY_MARKER"));

    // SpecialistScoped profile must also exclude partitioned `identity:core:*` snapshots
    let mut spec_req = base_ctx_req(
        "Check specialist rules",
        ContextZone::Enterprise,
        InjectionProfile::SpecialistScoped,
    );
    spec_req.allowed_zones = vec![ContextZone::Enterprise, ContextZone::Global];
    let spec_resolved = h
        .engine
        .resolve_context(&spec_req)
        .await
        .expect("resolve specialist");
    assert!(
        spec_resolved
            .snapshots
            .iter()
            .all(|s| !s.snapshot_key.starts_with("identity:core")),
        "SpecialistScoped must exclude identity:core:* snapshots"
    );

    // Continuity brief for Enterprise must include Enterprise + Global identity and NEVER Personal
    let ent_brief = h
        .engine
        .get_continuity_brief(Some(ContextZone::Enterprise), None)
        .await
        .expect("enterprise continuity brief");
    let ent_id_summary = ent_brief
        .identity_summary
        .expect("enterprise identity summary present");
    assert!(ent_id_summary.contains("ENTERPRISE_IDENTITY_MARKER"));
    assert!(ent_id_summary.contains("GLOBAL_IDENTITY_MARKER"));
    assert!(!ent_id_summary.contains("PERSONAL_IDENTITY_SECRET"));
    assert!(!ent_id_summary.contains("PERSONAL_PINNED_RULE"));

    // Continuity brief for Personal must include Personal + Global identity and NEVER Enterprise
    let pers_brief = h
        .engine
        .get_continuity_brief(Some(ContextZone::Personal), None)
        .await
        .expect("personal continuity brief");
    let pers_id_summary = pers_brief
        .identity_summary
        .expect("personal identity summary present");
    assert!(pers_id_summary.contains("PERSONAL_IDENTITY_SECRET"));
    assert!(pers_id_summary.contains("PERSONAL_PINNED_RULE"));
    assert!(pers_id_summary.contains("GLOBAL_IDENTITY_MARKER"));
    assert!(!pers_id_summary.contains("ENTERPRISE_IDENTITY_MARKER"));
}

#[tokio::test]
async fn project_snapshots_are_partitioned_by_zone_for_shared_slug() {
    use crate::continuity::summarizer::refresh_snapshots;

    let h = TestHarness::new("project-zone-iso");
    let cfg = jarvis_core::ContinuityConfig {
        llm_extraction_enabled: false,
        ..Default::default()
    };

    h.engine
        .remember(base_upsert(
            MemoryCategory::Semantic,
            ContextZone::Enterprise,
            "project:shared-slug",
            MemoryVisibility::Workforce,
            "Enterprise deployment topology",
            "ENTERPRISE_PROJECT_SECRET: deploys to prod-us-east k8s cluster.",
        ))
        .await
        .expect("remember enterprise project");

    h.engine
        .remember(base_upsert(
            MemoryCategory::Semantic,
            ContextZone::Personal,
            "project:shared-slug",
            MemoryVisibility::Workforce,
            "Personal weekend side-project note",
            "PERSONAL_PROJECT_SECRET: hobby Raspberry Pi sensor notes.",
        ))
        .await
        .expect("remember personal project");

    refresh_snapshots(&h.db, None, &cfg)
        .await
        .expect("refresh snapshots");

    let ent_snap = h
        .db
        .get_continuity_snapshot("project:enterprise:shared-slug")
        .expect("get ent snap")
        .expect("enterprise project snapshot exists");
    assert_eq!(ent_snap.zone, ContextZone::Enterprise);
    assert!(ent_snap.content_md.contains("ENTERPRISE_PROJECT_SECRET"));
    assert!(!ent_snap.content_md.contains("PERSONAL_PROJECT_SECRET"));

    let pers_snap = h
        .db
        .get_continuity_snapshot("project:personal:shared-slug")
        .expect("get pers snap")
        .expect("personal project snapshot exists");
    assert_eq!(pers_snap.zone, ContextZone::Personal);
    assert!(pers_snap.content_md.contains("PERSONAL_PROJECT_SECRET"));
    assert!(!pers_snap.content_md.contains("ENTERPRISE_PROJECT_SECRET"));

    // Enterprise resolution sees ONLY the Enterprise project snapshot
    let mut ent_req = base_ctx_req(
        "shared-slug deployment notes",
        ContextZone::Enterprise,
        InjectionProfile::OrchestratorFull,
    );
    ent_req.allowed_zones = vec![ContextZone::Enterprise, ContextZone::Global];
    ent_req.dry_run = true;

    let ent_resolved = h
        .engine
        .resolve_context(&ent_req)
        .await
        .expect("resolve enterprise project");
    let ent_rendered =
        h.engine
            .render_injection(&ent_resolved, InjectionProfile::OrchestratorFull, 2000);

    assert!(ent_resolved
        .snapshots
        .iter()
        .any(|s| s.snapshot_key == "project:enterprise:shared-slug"));
    assert!(ent_resolved
        .snapshots
        .iter()
        .all(|s| s.snapshot_key != "project:personal:shared-slug"
            && !s.content_md.contains("PERSONAL_PROJECT_SECRET")));
    assert!(ent_rendered
        .prompt_block
        .contains("ENTERPRISE_PROJECT_SECRET"));
    assert!(!ent_rendered
        .prompt_block
        .contains("PERSONAL_PROJECT_SECRET"));
}

#[tokio::test]
async fn refresh_snapshots_deletes_stale_snapshots_when_backing_memories_are_forgotten() {
    use crate::continuity::summarizer::refresh_snapshots;

    let h = TestHarness::new("stale-snapshot-delete");
    let cfg = jarvis_core::ContinuityConfig {
        llm_extraction_enabled: false,
        ..Default::default()
    };

    let id_mem = h
        .engine
        .remember(base_upsert(
            MemoryCategory::Identity,
            ContextZone::Enterprise,
            "global",
            MemoryVisibility::Workforce,
            "Temporary identity preference",
            "FORGOTTEN_IDENTITY_TOKEN: ephemeral preference.",
        ))
        .await
        .expect("remember identity");

    let proj_mem = h
        .engine
        .remember(base_upsert(
            MemoryCategory::Semantic,
            ContextZone::Enterprise,
            "project:ephemeral-app",
            MemoryVisibility::Workforce,
            "Temporary project fact",
            "FORGOTTEN_PROJECT_TOKEN: ephemeral microservice architecture.",
        ))
        .await
        .expect("remember project");

    refresh_snapshots(&h.db, None, &cfg)
        .await
        .expect("initial refresh");

    assert!(h
        .db
        .get_continuity_snapshot("identity:core:enterprise")
        .expect("get id")
        .is_some());
    assert!(h
        .db
        .get_continuity_snapshot("work:active_state:enterprise")
        .expect("get work")
        .is_some());
    assert!(h
        .db
        .get_continuity_snapshot("project:enterprise:ephemeral-app")
        .expect("get proj")
        .is_some());

    // Forget / delete all backing memories
    assert!(h.engine.forget(&id_mem.id).await.expect("forget id"));
    assert!(h.engine.forget(&proj_mem.id).await.expect("forget proj"));

    refresh_snapshots(&h.db, None, &cfg)
        .await
        .expect("cleanup refresh");

    assert!(
        h.db.get_continuity_snapshot("identity:core:enterprise")
            .expect("get id after")
            .is_none(),
        "empty identity:core:enterprise snapshot must be deleted"
    );
    assert!(
        h.db.get_continuity_snapshot("work:active_state:enterprise")
            .expect("get work after")
            .is_none(),
        "empty work:active_state:enterprise snapshot must be deleted"
    );
    assert!(
        h.db.get_continuity_snapshot("project:enterprise:ephemeral-app")
            .expect("get proj after")
            .is_none(),
        "empty project snapshot must be deleted"
    );

    let resolved = h
        .engine
        .resolve_context(&base_ctx_req(
            "ephemeral preference microservice",
            ContextZone::Enterprise,
            InjectionProfile::OrchestratorFull,
        ))
        .await
        .expect("resolve after forget");
    let rendered =
        h.engine
            .render_injection(&resolved, InjectionProfile::OrchestratorFull, 2000);

    assert!(resolved.snapshots.is_empty());
    assert!(!rendered.prompt_block.contains("FORGOTTEN_IDENTITY_TOKEN"));
    assert!(!rendered.prompt_block.contains("FORGOTTEN_PROJECT_TOKEN"));
}

#[test]
fn clarification_signal_reads_memory_key_and_remember_metadata_f5_4() {
    use crate::continuity::collector::normalize_signal;
    use crate::continuity::extractor::extract_deterministic;

    let signal = normalize_signal(
        ContinuitySignal {
            event_id: "evt-clar-f54".to_string(),
            source_kind: "clarification_answer".to_string(),
            agent_id: Some("jarvis".to_string()),
            thread_id: Some("t-clar".to_string()),
            run_id: Some("r-clar".to_string()),
            mission_id: None,
            zone: ContextZone::Global,
            scope: "global".to_string(),
            title: Some("Preferred writing style".to_string()),
            text: "Question: Preferred style?\nUser answer: Concise bullet points with code refs."
                .to_string(),
            metadata: json!({
                "remember": true,
                "memory_key": "user.style",
            }),
            occurred_at: Utc::now(),
        },
        "global",
    );

    let batch = extract_deterministic(&signal);
    assert_eq!(batch.memories.len(), 1);
    let cand = &batch.memories[0];
    assert!(cand.pinned, "remember: true must set pinned = true");
    assert_eq!(cand.category, MemoryCategory::Identity);
    assert_eq!(cand.supersedes_hint.as_deref(), Some("user.style"));
    assert!(cand.tags.iter().any(|t| t == "user.style"));

    // Legacy fallback keys (`remembered` + `remember_key`) must continue to work as well
    let legacy_signal = normalize_signal(
        ContinuitySignal {
            event_id: "evt-clar-legacy".to_string(),
            source_kind: "clarification_answer".to_string(),
            agent_id: Some("jarvis".to_string()),
            thread_id: None,
            run_id: None,
            mission_id: None,
            zone: ContextZone::Global,
            scope: "global".to_string(),
            title: Some("Deploy checklist".to_string()),
            text: "Always run smoke tests after canary deploy.".to_string(),
            metadata: json!({
                "remembered": true,
                "remember_key": "workflow.deploy",
            }),
            occurred_at: Utc::now(),
        },
        "global",
    );
    let legacy_batch = extract_deterministic(&legacy_signal);
    assert_eq!(legacy_batch.memories.len(), 1);
    assert!(legacy_batch.memories[0].pinned);
    assert_eq!(legacy_batch.memories[0].category, MemoryCategory::Procedural);
    assert_eq!(
        legacy_batch.memories[0].supersedes_hint.as_deref(),
        Some("workflow.deploy")
    );
}

#[tokio::test]
async fn remember_supersedes_same_title_active_memory_with_different_content_f5_6() {
    let h = TestHarness::new("remember-supersede-f56");

    let first = h
        .engine
        .remember(base_upsert(
            MemoryCategory::Identity,
            ContextZone::Global,
            "global",
            MemoryVisibility::Orchestrator,
            "user.timezone",
            "UTC",
        ))
        .await
        .expect("remember UTC");

    let second = h
        .engine
        .remember(base_upsert(
            MemoryCategory::Identity,
            ContextZone::Global,
            "global",
            MemoryVisibility::Orchestrator,
            "user.timezone",
            "PST",
        ))
        .await
        .expect("remember PST");

    assert_ne!(first.id, second.id);

    let first_after = h
        .db
        .get_continuity_memory(&first.id)
        .expect("get first")
        .expect("first row preserved");
    assert_eq!(first_after.status, MemoryStatus::Superseded);
    assert_eq!(
        first_after.superseded_by_id.as_deref(),
        Some(second.id.as_str())
    );

    let active = h
        .engine
        .list_memories(&ContinuityQuery {
            categories: vec![MemoryCategory::Identity],
            statuses: vec![MemoryStatus::Active],
            ..Default::default()
        })
        .await
        .expect("list active");
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].id, second.id);
    assert_eq!(active[0].content, "PST");
}

#[tokio::test]
async fn maintenance_decay_runs_once_per_24h_and_preserves_active_goals_f5_7() {
    let h = TestHarness::new("decay-ratelimit-f57");

    let mut semantic = base_upsert(
        MemoryCategory::Semantic,
        ContextZone::Enterprise,
        "project:ops",
        MemoryVisibility::Workforce,
        "Staging cluster host",
        "Staging API runs on staging-east-1.",
    );
    semantic.salience = Some(0.80);
    let saved_sem = h.engine.remember(semantic).await.expect("remember semantic");

    let mut goal = base_upsert(
        MemoryCategory::Goal,
        ContextZone::Enterprise,
        "project:ops",
        MemoryVisibility::Orchestrator,
        "Rotate staging TLS certificates",
        "Open loop to rotate TLS certs before month end.",
    );
    goal.subtype = "open_loop".to_string();
    goal.salience = Some(0.80);
    let saved_goal = h.engine.remember(goal).await.expect("remember goal");

    // Backdate both memories by 25 hours so the semantic memory is eligible for 1 daily decay step,
    // while the goal is below stale_loop_days (7d) and must remain untouched.
    let aged_ts = Utc::now() - Duration::hours(25);
    h.db.set_continuity_memory_updated_at_for_test(&saved_sem.id, aged_ts)
        .expect("backdate semantic");
    h.db.set_continuity_memory_updated_at_for_test(&saved_goal.id, aged_ts)
        .expect("backdate goal");

    // Run maintenance 5 times in rapid succession within the same day
    let mut total_decayed = 0usize;
    for i in 0..5 {
        let report = h
            .engine
            .run_maintenance_tick(false)
            .await
            .expect("run maintenance tick");
        total_decayed += report.decayed_count;
        if i > 0 {
            assert_eq!(
                report.decayed_count, 0,
                "tick #{i} within 24h must not re-run salience decay"
            );
        }
    }
    assert_eq!(total_decayed, 1);

    let sem_after = h
        .db
        .get_continuity_memory(&saved_sem.id)
        .expect("get sem")
        .expect("sem exists");
    let expected_salience = 0.80f32 * 0.96f32;
    assert!(
        (sem_after.salience - expected_salience).abs() < 1e-4,
        "expected semantic salience to decay exactly once to {expected_salience}, got {}",
        sem_after.salience
    );

    let goal_after = h
        .db
        .get_continuity_memory(&saved_goal.id)
        .expect("get goal")
        .expect("goal exists");
    assert!(
        (goal_after.salience - 0.80f32).abs() < 1e-4,
        "active Goal salience must never decay; got {}",
        goal_after.salience
    );
}

#[tokio::test]
async fn update_memory_invalidates_snapshots_for_old_and_new_zones_f5_7() {
    use crate::continuity::summarizer::refresh_snapshots;
    use jarvis_core::UpdateContinuityMemoryRequest;

    let h = TestHarness::new("update-invalidation-f57");
    let cfg = jarvis_core::ContinuityConfig {
        llm_extraction_enabled: false,
        ..Default::default()
    };

    let mem = h
        .engine
        .remember(base_upsert(
            MemoryCategory::Semantic,
            ContextZone::Enterprise,
            "project:portal",
            MemoryVisibility::Workforce,
            "Portal cache TTL",
            "Portal responses are cached for 60 seconds.",
        ))
        .await
        .expect("remember");

    let _personal_seed = h
        .engine
        .remember(base_upsert(
            MemoryCategory::Semantic,
            ContextZone::Personal,
            "global",
            MemoryVisibility::Orchestrator,
            "Personal book list",
            "Reading Designing Data-Intensive Applications.",
        ))
        .await
        .expect("remember personal");

    refresh_snapshots(&h.db, None, &cfg)
        .await
        .expect("refresh snapshots");

    let ent_before = h
        .db
        .get_continuity_snapshot("work:active_state:enterprise")
        .expect("get ent")
        .expect("ent snapshot exists");
    let pers_before = h
        .db
        .get_continuity_snapshot("work:active_state:personal")
        .expect("get pers")
        .expect("pers snapshot exists");
    assert!(!ent_before.stale);
    assert!(!pers_before.stale);

    // Move memory from Enterprise -> Personal; BOTH Enterprise and Personal snapshots must become stale
    h.engine
        .update_memory(
            &mem.id,
            UpdateContinuityMemoryRequest {
                zone: Some(ContextZone::Personal),
                ..Default::default()
            },
        )
        .await
        .expect("update zone");

    let ent_after = h
        .db
        .get_continuity_snapshot("work:active_state:enterprise")
        .expect("get ent after")
        .expect("ent snapshot still exists");
    let pers_after = h
        .db
        .get_continuity_snapshot("work:active_state:personal")
        .expect("get pers after")
        .expect("pers snapshot still exists");
    assert!(
        ent_after.stale,
        "old zone snapshot must be marked stale when memory changes zone"
    );
    assert!(
        pers_after.stale,
        "new zone snapshot must be marked stale when memory changes zone"
    );
}

#[test]
fn agent_run_completed_ignores_assistant_prose_and_fenced_code_f5_8() {
    use crate::continuity::collector::normalize_signal;
    use crate::continuity::extractor::extract_deterministic;

    let transcript = "\
User: Can you explain how SQLite WAL mode works?
```rust
// TODO: never extract code block todos
// I prefer tabs inside code blocks
// Rule: always run fake_lint
```

Assistant: Sure! Here are some best practices:
I prefer using WAL mode for concurrent readers.
Always use parameterized queries and never use raw string interpolation.
Rule: always run cargo test before merging.
We need to follow up on vacuuming checkpoints and waiting on disk flush.
```sql
-- TODO: checkpoint WAL
-- Preference: always use synchronous=NORMAL
```";

    let signal = normalize_signal(
        ContinuitySignal {
            event_id: "evt-run-f58".to_string(),
            source_kind: "agent_run_completed".to_string(),
            agent_id: Some("jarvis".to_string()),
            thread_id: Some("t-f58".to_string()),
            run_id: Some("r-f58".to_string()),
            mission_id: None,
            zone: ContextZone::Enterprise,
            scope: "project:jarvis".to_string(),
            title: Some("SQLite WAL question".to_string()),
            text: transcript.to_string(),
            metadata: json!({}),
            occurred_at: Utc::now(),
        },
        "enterprise",
    );

    let batch = extract_deterministic(&signal);
    assert!(
        batch.memories.is_empty(),
        "neutral User + cue-rich Assistant + fenced code must extract 0 memories, got: {:?}",
        batch.memories
    );

    // Genuine user preference outside code blocks MUST still be extracted
    let user_pref_signal = normalize_signal(
        ContinuitySignal {
            event_id: "evt-run-f58-user".to_string(),
            source_kind: "agent_run_completed".to_string(),
            agent_id: Some("jarvis".to_string()),
            thread_id: Some("t-f58".to_string()),
            run_id: Some("r-f58-2".to_string()),
            mission_id: None,
            zone: ContextZone::Enterprise,
            scope: "project:jarvis".to_string(),
            title: None,
            text: "User: I prefer concise bullet summaries.\n\nAssistant: Got it! Rule: always run lint before merging.".to_string(),
            metadata: json!({}),
            occurred_at: Utc::now(),
        },
        "enterprise",
    );
    let user_batch = extract_deterministic(&user_pref_signal);
    assert_eq!(user_batch.memories.len(), 1);
    assert_eq!(user_batch.memories[0].category, MemoryCategory::Identity);
    assert!(user_batch.memories[0].content.contains("concise bullet summaries"));
}

#[tokio::test]
async fn multiword_recall_scored_finds_superseded_and_resolved_memories_via_fts5_f5_9() {
    let h = TestHarness::new("fts-historical-f59");

    let old_dec = h
        .engine
        .remember(base_upsert(
            MemoryCategory::Episodic,
            ContextZone::Enterprise,
            "project:billing",
            MemoryVisibility::Workforce,
            "Billing ledger database choice",
            "Team initially selected PostgreSQL for the enterprise billing ledger storage backend.",
        ))
        .await
        .expect("remember old");

    let mut new_dec = base_upsert(
        MemoryCategory::Episodic,
        ContextZone::Enterprise,
        "project:billing",
        MemoryVisibility::Workforce,
        "Billing ledger database choice",
        "Team switched to SQLite WAL for the enterprise billing ledger storage backend.",
    );
    new_dec.supersedes_id = Some(old_dec.id.clone());
    let _new_saved = h.engine.remember(new_dec).await.expect("remember new");

    // Non-contiguous multi-word query ("PostgreSQL backend") must hit the Superseded row via FTS5
    let hits = h
        .engine
        .recall(&ContinuityQuery {
            query: Some("PostgreSQL backend".to_string()),
            zones: vec![ContextZone::Enterprise],
            statuses: vec![MemoryStatus::Superseded],
            limit: 10,
            ..Default::default()
        })
        .await
        .expect("recall superseded");

    let hit = hits
        .iter()
        .find(|m| m.memory.id == old_dec.id)
        .expect("superseded memory must be recalled via multi-word FTS5 query");
    assert_eq!(hit.memory.status, MemoryStatus::Superseded);
    assert!(
        hit.fts_score > 0.0,
        "historical recall should use FTS5 and produce fts_score > 0"
    );
}

#[tokio::test]
async fn cross_zone_entity_isolation_preserves_distinct_entities_and_one_hop_graphs_f5_10() {
    let h = TestHarness::new("entity-zone-isolation-f510");

    // 1. Create an Enterprise entity `slug = "alice"` and link an Enterprise memory
    //    (memory text intentionally omits "alice" so it is ONLY reachable via 1-hop entity edge)
    let ent_alice = h
        .db
        .upsert_continuity_entity(
            "alice",
            "person",
            "Alice Enterprise",
            &["alice".to_string(), "alice-corp".to_string()],
            ContextZone::Enterprise,
            "project:payments",
            "Enterprise payments tech lead",
        )
        .expect("upsert enterprise alice");
    let ent_mem = h
        .engine
        .remember(base_upsert(
            MemoryCategory::Semantic,
            ContextZone::Enterprise,
            "project:payments",
            MemoryVisibility::Workforce,
            "ENTERPRISE_Q4_CUTOVER_PLAN",
            "Production ledger cutover happens Friday at 18:00 UTC.",
        ))
        .await
        .expect("remember enterprise memory");
    h.db.add_continuity_edge("memory", &ent_mem.id, "mentions", "entity", &ent_alice.id, 1.0)
        .expect("link enterprise memory to enterprise alice");

    // 2. Now upsert `slug = "alice"` in `Personal` zone and link a Personal memory
    let pers_alice = h
        .db
        .upsert_continuity_entity(
            "alice",
            "person",
            "Alice Personal",
            &["alice".to_string(), "alice-home".to_string()],
            ContextZone::Personal,
            "global",
            "Personal hiking friend",
        )
        .expect("upsert personal alice");
    let pers_mem = h
        .engine
        .remember(base_upsert(
            MemoryCategory::Semantic,
            ContextZone::Personal,
            "global",
            MemoryVisibility::Orchestrator,
            "PERSONAL_WEEKEND_HIKE",
            "Bring trail snacks and extra water bottles on Saturday.",
        ))
        .await
        .expect("remember personal memory");
    h.db.add_continuity_edge("memory", &pers_mem.id, "mentions", "entity", &pers_alice.id, 1.0)
        .expect("link personal memory to personal alice");

    // Both entities must coexist distinctly without overwriting each other's zone
    assert_ne!(
        ent_alice.id, pers_alice.id,
        "Enterprise and Personal entities with the same slug must have distinct IDs"
    );

    let ent_entities = h
        .engine
        .list_entities(Some(ContextZone::Enterprise), None, 50)
        .await
        .expect("list enterprise entities");
    assert!(
        ent_entities
            .iter()
            .any(|e| e.id == ent_alice.id && e.slug == "alice" && e.zone == ContextZone::Enterprise),
        "Enterprise alice must remain visible in Enterprise zone"
    );
    assert!(
        ent_entities.iter().all(|e| e.id != pers_alice.id),
        "Personal alice must not appear in Enterprise entity list"
    );

    let pers_entities = h
        .engine
        .list_entities(Some(ContextZone::Personal), None, 50)
        .await
        .expect("list personal entities");
    assert!(
        pers_entities
            .iter()
            .any(|e| e.id == pers_alice.id && e.slug == "alice" && e.zone == ContextZone::Personal),
        "Personal alice must appear in Personal zone"
    );
    assert!(
        pers_entities.iter().all(|e| e.id != ent_alice.id),
        "Enterprise alice must not appear in Personal entity list"
    );

    // Re-upserting `slug = "alice"` in Enterprise updates Enterprise's row in-place
    // without touching Personal's row
    let ent_alice_updated = h
        .db
        .upsert_continuity_entity(
            "alice",
            "person",
            "Alice Enterprise",
            &["alice-lead".to_string()],
            ContextZone::Enterprise,
            "project:payments",
            "Enterprise payments staff lead",
        )
        .expect("re-upsert enterprise alice");
    assert_eq!(ent_alice_updated.id, ent_alice.id);
    assert_eq!(ent_alice_updated.zone, ContextZone::Enterprise);
    assert!(ent_alice_updated.aliases.iter().any(|a| a == "alice-corp"));
    assert!(ent_alice_updated.aliases.iter().any(|a| a == "alice-lead"));

    // 3. Enterprise 1-hop resolution for "alice" surfaces Enterprise entity + memory ONLY
    let mut ent_req = base_ctx_req(
        "What is the latest update from alice?",
        ContextZone::Enterprise,
        InjectionProfile::OrchestratorFull,
    );
    ent_req.dry_run = true;
    let ent_resolved = h
        .engine
        .resolve_context(&ent_req)
        .await
        .expect("resolve enterprise context");
    assert!(
        ent_resolved.entities.iter().any(|e| e.id == ent_alice.id),
        "Enterprise resolution must match Enterprise alice entity"
    );
    assert!(
        ent_resolved.entities.iter().all(|e| e.id != pers_alice.id),
        "Enterprise resolution must never include Personal alice entity"
    );
    let ent_hit = ent_resolved
        .memories
        .iter()
        .find(|m| m.memory.id == ent_mem.id)
        .expect("Enterprise 1-hop linked memory must be surfaced via Enterprise alice");
    assert!(ent_hit.entity_score > 0.0);
    assert!(
        ent_resolved.memories.iter().all(|m| m.memory.id != pers_mem.id),
        "Enterprise resolution must never leak Personal 1-hop memory"
    );

    // 4. Personal 1-hop resolution for "alice" surfaces Personal entity + memory ONLY
    let mut pers_req = base_ctx_req(
        "What plans did we make with alice?",
        ContextZone::Personal,
        InjectionProfile::OrchestratorFull,
    );
    pers_req.dry_run = true;
    let pers_resolved = h
        .engine
        .resolve_context(&pers_req)
        .await
        .expect("resolve personal context");
    assert!(
        pers_resolved.entities.iter().any(|e| e.id == pers_alice.id),
        "Personal resolution must match Personal alice entity"
    );
    assert!(
        pers_resolved.entities.iter().all(|e| e.id != ent_alice.id),
        "Personal resolution must never include Enterprise alice entity"
    );
    let pers_hit = pers_resolved
        .memories
        .iter()
        .find(|m| m.memory.id == pers_mem.id)
        .expect("Personal 1-hop linked memory must be surfaced via Personal alice");
    assert!(pers_hit.entity_score > 0.0);
    assert!(
        pers_resolved.memories.iter().all(|m| m.memory.id != ent_mem.id),
        "Personal resolution must never leak Enterprise 1-hop memory"
    );
}

#[tokio::test]
async fn deterministic_signals_do_not_starve_hourly_llm_extraction_cap_f5_10() {
    use crate::continuity::ports::ContinuityLlmPort;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingMockLlm {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl ContinuityLlmPort for CountingMockLlm {
        fn is_available(&self) -> bool {
            true
        }

        async fn complete_utility(
            &self,
            _system_prompt: &str,
            _user_prompt: &str,
        ) -> anyhow::Result<Option<String>> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(Some(
                json!({
                    "memories": [{
                        "category": "semantic",
                        "subtype": "fact",
                        "title": format!("LLM extracted fact #{n}"),
                        "content": format!("Structured fact extracted by LLM on call #{n}."),
                        "tags": ["llm-test"],
                        "confidence": 0.9,
                        "salience": 0.75
                    }],
                    "entities": [],
                    "resolved_loop_titles": []
                })
                .to_string(),
            ))
        }
    }

    let suffix = Uuid::new_v4();
    let db_path = std::env::temp_dir().join(format!("jarvis-cont-llm-cap-{suffix}.db"));
    let kb_dir = std::env::temp_dir().join(format!("jarvis-cont-kb-llm-cap-{suffix}"));
    let db = Arc::new(Database::open(&db_path).expect("open temp db"));
    let bus = Arc::new(EventBus::with_redaction(Arc::clone(&db), 4, true));
    let kb = Arc::new(KnowledgeBase::open(kb_dir.clone()).expect("open temp kb"));
    let mock_llm = Arc::new(CountingMockLlm {
        calls: AtomicUsize::new(0),
    });

    let mut mem_cfg = MemoryConfig::default();
    mem_cfg.continuity.llm_extraction_enabled = true;
    mem_cfg.continuity.max_extractions_per_hour = 20;
    let config = Arc::new(RwLock::new(mem_cfg));

    let engine = DefaultContinuityEngine::new(
        Arc::clone(&db),
        bus as Arc<dyn ContinuityEventPublisher>,
        Arc::clone(&kb) as Arc<dyn ContinuityWikiPort>,
        Arc::clone(&mock_llm) as Arc<dyn ContinuityLlmPort>,
        config,
    );

    // 1. Ingest 150 short deterministic signals (<30 chars, never invoke LLM)
    for i in 0..150 {
        let outcome = engine
            .ingest_signal(ContinuitySignal {
                event_id: format!("short-det-{i}"),
                source_kind: "chat".to_string(),
                agent_id: Some("jarvis".to_string()),
                thread_id: Some("t-burst".to_string()),
                run_id: None,
                mission_id: None,
                zone: ContextZone::Enterprise,
                scope: "project:payments".to_string(),
                title: None,
                text: "ok sounds good".to_string(),
                metadata: json!({}),
                occurred_at: Utc::now(),
            })
            .await
            .expect("ingest short signal");
        assert!(!outcome.deduped);
        assert!(!outcome.used_llm);
    }

    let since = Utc::now() - Duration::hours(1);
    assert_eq!(mock_llm.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        db.count_recent_continuity_signals(since)
            .expect("count llm signals after deterministic burst"),
        0,
        "deterministic-only signals must not count against llm_max_extractions_per_hour"
    );

    // 2. Subsequent 20 LLM-eligible signals MUST all succeed using the LLM despite the 150 deterministic signals
    for i in 0..20 {
        let outcome = engine
            .ingest_signal(ContinuitySignal {
                event_id: format!("llm-eligible-{i}"),
                source_kind: "chat".to_string(),
                agent_id: Some("jarvis".to_string()),
                thread_id: Some("t-llm".to_string()),
                run_id: None,
                mission_id: None,
                zone: ContextZone::Enterprise,
                scope: "project:payments".to_string(),
                title: Some(format!("Architecture note {i}")),
                text: format!(
                    "We reviewed settlement batching throughput metric #{i} across regional shards today."
                ),
                metadata: json!({}),
                occurred_at: Utc::now(),
            })
            .await
            .expect("ingest llm-eligible signal");
        assert!(
            outcome.used_llm,
            "LLM-eligible signal #{i} must not be starved by prior deterministic signals"
        );
    }

    assert_eq!(mock_llm.calls.load(Ordering::SeqCst), 20);
    assert_eq!(
        db.count_recent_continuity_signals(since)
            .expect("count llm signals at cap"),
        20
    );

    // 3. The 21st LLM-eligible signal MUST be rate-limited (cap = 20), falling back to deterministic extraction
    let capped_outcome = engine
        .ingest_signal(ContinuitySignal {
            event_id: "llm-eligible-over-cap".to_string(),
            source_kind: "chat".to_string(),
            agent_id: Some("jarvis".to_string()),
            thread_id: Some("t-llm".to_string()),
            run_id: None,
            mission_id: None,
            zone: ContextZone::Enterprise,
            scope: "project:payments".to_string(),
            title: None,
            text: "I prefer concise status tables with clear deployment timestamps for every release."
                .to_string(),
            metadata: json!({}),
            occurred_at: Utc::now(),
        })
        .await
        .expect("ingest over-cap signal");
    assert!(
        !capped_outcome.used_llm,
        "21st LLM-eligible signal must be rate-limited once 20 LLM extractions ran this hour"
    );
    assert_eq!(mock_llm.calls.load(Ordering::SeqCst), 20);
    assert!(
        capped_outcome.memories_created >= 1,
        "deterministic extraction must still run when LLM extraction is rate-limited"
    );

    drop(engine);
    drop(db);
    let _ = fs::remove_file(&db_path);
    let _ = fs::remove_file(format!("{}-wal", db_path.display()));
    let _ = fs::remove_file(format!("{}-shm", db_path.display()));
    let _ = fs::remove_dir_all(&kb_dir);
}

#[tokio::test]
async fn ingest_signal_replays_failed_and_stale_processing_signals_end_to_end_f5_10() {
    let h = TestHarness::new("signal-reclaim-e2e-f510");

    // 1. Seed a failed signal claim, then replay the same event_id via `ingest_signal`
    let failed_claim = h
        .db
        .claim_continuity_signal("evt-e2e-failed", "chat", None, None, None)
        .expect("claim failed seed")
        .expect("initial claim");
    assert!(h
        .db
        .fail_continuity_signal(&failed_claim.id, "transient error")
        .expect("mark failed"));

    let replayed_failed = h
        .engine
        .ingest_signal(ContinuitySignal {
            event_id: "evt-e2e-failed".to_string(),
            source_kind: "chat".to_string(),
            agent_id: Some("jarvis".to_string()),
            thread_id: Some("t-reclaim".to_string()),
            run_id: None,
            mission_id: None,
            zone: ContextZone::Enterprise,
            scope: "project:payments".to_string(),
            title: None,
            text: "I prefer structured changelogs on every payments release.".to_string(),
            metadata: json!({}),
            occurred_at: Utc::now(),
        })
        .await
        .expect("replay failed signal");
    assert!(
        !replayed_failed.deduped,
        "failed signal must be reclaimed and processed on replay"
    );
    assert_eq!(replayed_failed.memories_created, 1);

    // Replaying the now-completed signal MUST be deduped
    let deduped_completed = h
        .engine
        .ingest_signal(ContinuitySignal {
            event_id: "evt-e2e-failed".to_string(),
            source_kind: "chat".to_string(),
            agent_id: Some("jarvis".to_string()),
            thread_id: Some("t-reclaim".to_string()),
            run_id: None,
            mission_id: None,
            zone: ContextZone::Enterprise,
            scope: "project:payments".to_string(),
            title: None,
            text: "I prefer structured changelogs on every payments release.".to_string(),
            metadata: json!({}),
            occurred_at: Utc::now(),
        })
        .await
        .expect("replay completed signal");
    assert!(
        deduped_completed.deduped,
        "completed signal must NOT be reclaimed on replay"
    );

    // 2. Seed a fresh `processing` signal -> replay MUST be deduped
    let crashed_claim = h
        .db
        .claim_continuity_signal("evt-e2e-crashed", "chat", None, None, None)
        .expect("claim crashed seed")
        .expect("initial crashed claim");

    let deduped_fresh = h
        .engine
        .ingest_signal(ContinuitySignal {
            event_id: "evt-e2e-crashed".to_string(),
            source_kind: "chat".to_string(),
            agent_id: Some("jarvis".to_string()),
            thread_id: Some("t-reclaim".to_string()),
            run_id: None,
            mission_id: None,
            zone: ContextZone::Enterprise,
            scope: "project:payments".to_string(),
            title: None,
            text: "We decided to deploy canary traffic before full regional rollout.".to_string(),
            metadata: json!({}),
            occurred_at: Utc::now(),
        })
        .await
        .expect("replay fresh processing signal");
    assert!(
        deduped_fresh.deduped,
        "fresh processing signal (<5m) must NOT be reclaimed"
    );

    // 3. Backdate the crashed `processing` signal to >5 minutes old -> replay MUST reclaim & ingest
    let stale_ts = Utc::now() - Duration::minutes(6);
    h.db.set_continuity_signal_timestamps_for_test(&crashed_claim.id, stale_ts, stale_ts)
        .expect("backdate crashed signal");

    let replayed_stale = h
        .engine
        .ingest_signal(ContinuitySignal {
            event_id: "evt-e2e-crashed".to_string(),
            source_kind: "chat".to_string(),
            agent_id: Some("jarvis".to_string()),
            thread_id: Some("t-reclaim".to_string()),
            run_id: None,
            mission_id: None,
            zone: ContextZone::Enterprise,
            scope: "project:payments".to_string(),
            title: None,
            text: "We decided to deploy canary traffic before full regional rollout.".to_string(),
            metadata: json!({}),
            occurred_at: Utc::now(),
        })
        .await
        .expect("replay stale processing signal");
    assert!(
        !replayed_stale.deduped,
        "stale processing signal (>5m) must be reclaimed and processed on replay"
    );
    assert_eq!(replayed_stale.memories_created, 1);
}


