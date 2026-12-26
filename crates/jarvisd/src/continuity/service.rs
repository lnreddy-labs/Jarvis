use crate::continuity::collector::{
    normalize_signal, sanitize_memory_patch, sanitize_memory_upsert,
};
use crate::continuity::consolidator::{
    consolidate_extraction, extract_and_link_entities_for_memory,
};
use crate::continuity::extractor::extract_with_optional_llm;
use crate::continuity::injector;
use crate::continuity::ports::{
    ContinuityEventPublisher, ContinuityLlmPort, ContinuityPort, ContinuityWikiPort,
};
use crate::continuity::resolver;
use crate::continuity::summarizer;
use crate::continuity::temporal::build_temporal_cue;
use crate::db::Database;
use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use jarvis_core::{
    BusEvent, ContextRequest, ContextZone, ContinuityConfig, ContinuityEntity,
    ContinuityInjectionRecord, ContinuityMemory, ContinuityPreviewRequest,
    ContinuityPreviewResponse, ContinuityQuery, ContinuitySignal, ContinuityStateBrief,
    CorrelationContext, EventKind, IngestOutcome, InjectionProfile, LiveOperationalSummary,
    MaintenanceReport, MemoryCategory, MemoryConfig, MemoryStatus, RenderedContextInjection,
    ResolvedContext, ScoredMemory, UpdateContinuityMemoryRequest, UpsertContinuityMemory,
};
use serde_json::json;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

pub struct DefaultContinuityEngine {
    db: Arc<Database>,
    events: Arc<dyn ContinuityEventPublisher>,
    wiki: Arc<dyn ContinuityWikiPort>,
    llm: Option<Arc<dyn ContinuityLlmPort>>,
    config: Arc<RwLock<MemoryConfig>>,
    last_maintenance_at: RwLock<Option<DateTime<Utc>>>,
    last_decay_run_at: Mutex<Option<DateTime<Utc>>>,
}

impl DefaultContinuityEngine {
    pub fn new(
        db: Arc<Database>,
        events: Arc<dyn ContinuityEventPublisher>,
        wiki: Arc<dyn ContinuityWikiPort>,
        llm: Arc<dyn ContinuityLlmPort>,
        config: Arc<RwLock<MemoryConfig>>,
    ) -> Self {
        Self {
            db,
            events,
            wiki,
            llm: Some(llm),
            config,
            last_maintenance_at: RwLock::new(None),
            last_decay_run_at: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub(crate) fn new_for_tests(
        db: Arc<Database>,
        events: Arc<dyn ContinuityEventPublisher>,
        wiki: Arc<dyn ContinuityWikiPort>,
        config: Arc<RwLock<MemoryConfig>>,
    ) -> Self {
        Self {
            db,
            events,
            wiki,
            llm: None,
            config,
            last_maintenance_at: RwLock::new(None),
            last_decay_run_at: Mutex::new(None),
        }
    }

    fn continuity_cfg(&self) -> ContinuityConfig {
        self.config
            .read()
            .expect("memory config rwlock poisoned")
            .continuity
            .clone()
    }

    fn budget_for_profile(&self, cfg: &ContinuityConfig, profile: InjectionProfile) -> usize {
        match profile {
            InjectionProfile::OrchestratorFull => cfg.full_budget_tokens,
            InjectionProfile::OrchestratorDelta => cfg.delta_budget_tokens,
            InjectionProfile::SpecialistScoped => cfg.specialist_budget_tokens,
            InjectionProfile::SwarmWorkerMinimal => cfg.swarm_budget_tokens,
            InjectionProfile::SpokenExecutive => cfg.voice_budget_tokens,
        }
    }

    fn emit_bus_event(
        &self,
        topic: &str,
        kind: EventKind,
        agent_id: Option<String>,
        thread_id: Option<String>,
        run_id: Option<String>,
        mission_id: Option<String>,
        payload: serde_json::Value,
    ) {
        let event = BusEvent::new(
            topic,
            kind,
            agent_id,
            thread_id,
            run_id,
            CorrelationContext::root(),
            payload,
        )
        .with_mission_id(mission_id);
        let _ = self.events.publish(event);
    }
}

#[async_trait]
impl ContinuityPort for DefaultContinuityEngine {
    async fn resolve_context(&self, req: &ContextRequest) -> Result<ResolvedContext> {
        let cfg = self.continuity_cfg();
        if !cfg.enabled {
            let now = Utc::now();
            return Ok(ResolvedContext {
                profile: req.profile,
                zone: req.zone,
                temporal: build_temporal_cue(now, None, &[], cfg.open_loop_stale_days),
                snapshots: Vec::new(),
                memories: Vec::new(),
                open_loops: Vec::new(),
                entities: Vec::new(),
                live_overlay: LiveOperationalSummary::default(),
                resolution_ms: 0,
            });
        }
        let req_owned = req.clone();
        self.db
            .read_blocking(move |db| resolver::resolve_context(db, &req_owned, &cfg))
            .await
    }

    fn render_injection(
        &self,
        resolved: &ResolvedContext,
        profile: InjectionProfile,
        budget_tokens: usize,
    ) -> RenderedContextInjection {
        injector::render_injection(resolved, profile, budget_tokens, None)
    }

    async fn prepare_injection(&self, req: &ContextRequest) -> Result<RenderedContextInjection> {
        let started = Instant::now();
        let cfg = self.continuity_cfg();
        if !cfg.enabled {
            return Ok(RenderedContextInjection {
                prompt_block: String::new(),
                token_estimate: 0,
                memory_ids: Vec::new(),
                snapshot_keys: Vec::new(),
                profile: req.profile,
                latency_ms: 0,
                provenance_id: None,
            });
        }

        let resolved = self.resolve_context(req).await?;
        let budget = req
            .budget_tokens
            .unwrap_or_else(|| self.budget_for_profile(&cfg, req.profile));
        let mut rendered = injector::render_injection(&resolved, req.profile, budget, req.since_ts);
        rendered.latency_ms = started.elapsed().as_millis() as u64;

        if !req.dry_run && !rendered.prompt_block.is_empty() {
            if let Ok(rec) = self.db.record_continuity_injection(
                req.run_id.as_deref(),
                req.thread_id.as_deref(),
                &req.agent_id,
                req.profile,
                &rendered.memory_ids,
                &rendered.snapshot_keys,
                rendered.token_estimate,
                rendered.latency_ms,
            ) {
                rendered.provenance_id = Some(rec.id);
            }
        }

        Ok(rendered)
    }

    async fn ingest_signal(&self, signal: ContinuitySignal) -> Result<IngestOutcome> {
        let cfg = self.continuity_cfg();
        if !cfg.enabled {
            return Ok(IngestOutcome::default());
        }

        let claim = match self.db.claim_continuity_signal(
            &signal.event_id,
            &signal.source_kind,
            signal.thread_id.as_deref(),
            signal.run_id.as_deref(),
            signal.agent_id.as_deref(),
        )? {
            Some(c) => c,
            None => {
                return Ok(IngestOutcome {
                    signal_id: signal.event_id,
                    deduped: true,
                    ..Default::default()
                });
            }
        };

        let normalized = normalize_signal(signal, &cfg.default_zone);
        if normalized.blocked_as_secret_only || normalized.text.trim().is_empty() {
            let _ = self.db.complete_continuity_signal(&claim.id, 0);
            return Ok(IngestOutcome {
                signal_id: claim.id,
                deduped: false,
                ..Default::default()
            });
        }

        let batch = extract_with_optional_llm(
            &self.db,
            self.llm.as_deref(),
            Some(&claim.id),
            &normalized,
            &cfg,
        )
        .await;
        let used_llm = batch.used_llm;

        let db_for_consolidate = Arc::clone(&self.db);
        let normalized_for_consolidate = normalized.clone();
        let consolidate_res = tokio::task::spawn_blocking(move || {
            consolidate_extraction(&db_for_consolidate, &normalized_for_consolidate, batch)
        })
        .await
        .map_err(|err| anyhow::anyhow!("continuity consolidation task failed: {err}"))
        .and_then(|res| res);

        let stats = match consolidate_res {
            Ok(s) => s,
            Err(err) => {
                let _ = self
                    .db
                    .fail_continuity_signal(&claim.id, &err.to_string());
                return Err(err);
            }
        };

        let total_extracted = (stats.memories_created + stats.memories_updated) as u32;
        let _ = self
            .db
            .complete_continuity_signal(&claim.id, total_extracted);

        self.emit_bus_event(
            "continuity.signal.ingested",
            EventKind::ContinuitySignalIngested,
            normalized.agent_id.clone(),
            normalized.thread_id.clone(),
            normalized.run_id.clone(),
            normalized.mission_id.clone(),
            json!({
                "signal_id": claim.id,
                "event_id": normalized.event_id,
                "source_kind": normalized.source_kind,
                "zone": normalized.zone.as_str(),
                "scope": normalized.scope,
                "memories_created": stats.memories_created,
                "memories_updated": stats.memories_updated,
                "memories_superseded": stats.memories_superseded,
                "entities_linked": stats.entities_linked,
                "loops_resolved": stats.loops_resolved,
                "used_llm": used_llm,
            }),
        );

        if stats.memories_created > 0
            || stats.memories_updated > 0
            || stats.memories_superseded > 0
            || stats.loops_resolved > 0
        {
            self.emit_bus_event(
                "continuity.memory.updated",
                EventKind::ContinuityMemoryUpdated,
                normalized.agent_id.clone(),
                normalized.thread_id.clone(),
                normalized.run_id.clone(),
                normalized.mission_id.clone(),
                json!({
                    "action": "signal_consolidated",
                    "zone": normalized.zone.as_str(),
                    "scope": normalized.scope,
                    "created": stats.memories_created,
                    "updated": stats.memories_updated,
                    "superseded": stats.memories_superseded,
                    "loops_resolved": stats.loops_resolved,
                }),
            );
        }

        Ok(IngestOutcome {
            signal_id: claim.id,
            deduped: false,
            memories_created: stats.memories_created,
            memories_updated: stats.memories_updated,
            memories_superseded: stats.memories_superseded,
            entities_linked: stats.entities_linked,
            used_llm,
        })
    }

    async fn remember(&self, mut input: UpsertContinuityMemory) -> Result<ContinuityMemory> {
        sanitize_memory_upsert(&mut input)?;

        let explicit_supersedes = input.supersedes_id.clone();

        // Dedup exact identical active memory or supersede same-title active memory when no explicit supersession is requested
        let saved = if explicit_supersedes.is_none() {
            if let Some(existing) = self.db.find_similar_active_memory(
                input.category,
                input.zone,
                &input.scope,
                &input.title,
            )? {
                if existing.title.eq_ignore_ascii_case(&input.title)
                    && existing.content.eq_ignore_ascii_case(&input.content)
                {
                    self.db
                        .reinforce_continuity_memory(&existing.id, None, &input.tags, 0.05)?
                        .unwrap_or(existing)
                } else if existing.title.eq_ignore_ascii_case(&input.title) {
                    let created = self.db.insert_continuity_memory(&input)?;
                    let _ = self
                        .db
                        .supersede_continuity_memory(&existing.id, &created.id)?;
                    let _ = self.db.add_continuity_edge(
                        "memory",
                        &created.id,
                        "supersedes",
                        "memory",
                        &existing.id,
                        1.0,
                    );
                    created
                } else {
                    self.db.insert_continuity_memory(&input)?
                }
            } else {
                self.db.insert_continuity_memory(&input)?
            }
        } else {
            let created = self.db.insert_continuity_memory(&input)?;
            if let Some(ref old_id) = explicit_supersedes {
                let _ = self.db.add_continuity_edge(
                    "memory",
                    &created.id,
                    "supersedes",
                    "memory",
                    old_id,
                    1.0,
                );
            }
            created
        };

        let _ = extract_and_link_entities_for_memory(&self.db, &saved);
        let _ = self.db.mark_snapshots_stale(Some(saved.zone), None);
        if saved.category == MemoryCategory::Identity || saved.zone == ContextZone::Global {
            let _ = self
                .db
                .mark_snapshots_stale(Some(ContextZone::Global), None);
        }

        self.emit_bus_event(
            "continuity.memory.updated",
            EventKind::ContinuityMemoryUpdated,
            None,
            saved.source_thread_id.clone(),
            saved.source_run_id.clone(),
            saved.source_mission_id.clone(),
            json!({
                "action": "remembered",
                "memory_id": saved.id,
                "category": saved.category.as_str(),
                "zone": saved.zone.as_str(),
                "scope": saved.scope,
                "title": saved.title,
            }),
        );

        Ok(saved)
    }

    async fn update_memory(
        &self,
        id: &str,
        mut patch: UpdateContinuityMemoryRequest,
    ) -> Result<Option<ContinuityMemory>> {
        sanitize_memory_patch(&mut patch)?;
        let previous = self.db.get_continuity_memory(id)?;
        let updated = self.db.update_continuity_memory(id, &patch)?;
        if let Some(ref mem) = updated {
            let zone_changed = previous.as_ref().is_some_and(|old| old.zone != mem.zone);
            let touches_identity = mem.category == MemoryCategory::Identity
                || previous
                    .as_ref()
                    .is_some_and(|old| old.category == MemoryCategory::Identity);
            let touches_global = mem.zone == ContextZone::Global
                || previous
                    .as_ref()
                    .is_some_and(|old| old.zone == ContextZone::Global);

            if touches_identity || touches_global || zone_changed {
                let _ = self.db.mark_snapshots_stale(None, None);
            } else {
                let _ = self.db.mark_snapshots_stale(Some(mem.zone), None);
            }
            self.emit_bus_event(
                "continuity.memory.updated",
                EventKind::ContinuityMemoryUpdated,
                None,
                mem.source_thread_id.clone(),
                mem.source_run_id.clone(),
                mem.source_mission_id.clone(),
                json!({
                    "action": "updated",
                    "memory_id": mem.id,
                    "status": mem.status.as_str(),
                    "zone": mem.zone.as_str(),
                }),
            );
        }
        Ok(updated)
    }

    async fn forget(&self, id: &str) -> Result<bool> {
        let existing = self.db.get_continuity_memory(id)?;
        let deleted = self.db.delete_continuity_memory(id)?;
        if deleted {
            let touches_global_or_identity = existing.as_ref().is_some_and(|m| {
                m.category == MemoryCategory::Identity || m.zone == ContextZone::Global
            });
            if touches_global_or_identity {
                let _ = self.db.mark_snapshots_stale(None, None);
            } else {
                let zone = existing.as_ref().map(|m| m.zone);
                let _ = self.db.mark_snapshots_stale(zone, None);
            }
            self.emit_bus_event(
                "continuity.memory.updated",
                EventKind::ContinuityMemoryUpdated,
                None,
                None,
                None,
                None,
                json!({
                    "action": "forgotten",
                    "memory_id": id,
                }),
            );
        }
        Ok(deleted)
    }

    async fn recall(&self, query: &ContinuityQuery) -> Result<Vec<ScoredMemory>> {
        let cfg = self.continuity_cfg();
        let query_owned = query.clone();
        let stale_days = cfg.open_loop_stale_days;
        self.db
            .read_blocking(move |db| resolver::recall_scored(db, &query_owned, stale_days))
            .await
    }

    async fn list_memories(&self, query: &ContinuityQuery) -> Result<Vec<ContinuityMemory>> {
        let query_owned = query.clone();
        self.db
            .read_blocking(move |db| db.list_continuity_memories(&query_owned))
            .await
    }

    async fn list_open_loops(
        &self,
        zone: Option<ContextZone>,
        include_resolved: bool,
    ) -> Result<Vec<ContinuityMemory>> {
        self.db
            .read_blocking(move |db| {
                let zones = zone.map(|z| vec![z]).unwrap_or_default();
                if !include_resolved {
                    return db.list_active_open_loops(&zones, 100);
                }
                let mut items = db.list_continuity_memories(&ContinuityQuery {
                    query: None,
                    categories: vec![MemoryCategory::Goal],
                    zones,
                    scopes: Vec::new(),
                    statuses: vec![MemoryStatus::Active, MemoryStatus::Resolved],
                    visibilities: Vec::new(),
                    limit: 100,
                })?;
                items.sort_by(|a, b| {
                    let a_active = a.status == MemoryStatus::Active;
                    let b_active = b.status == MemoryStatus::Active;
                    b_active
                        .cmp(&a_active)
                        .then_with(|| match (a.due_at, b.due_at) {
                            (Some(da), Some(db_t)) => da.cmp(&db_t),
                            (Some(_), None) => std::cmp::Ordering::Less,
                            (None, Some(_)) => std::cmp::Ordering::Greater,
                            (None, None) => std::cmp::Ordering::Equal,
                        })
                        .then_with(|| b.updated_at.cmp(&a.updated_at))
                });
                Ok(items)
            })
            .await
    }

    async fn resolve_open_loop(
        &self,
        memory_id: &str,
        resolution_note: Option<&str>,
    ) -> Result<Option<ContinuityMemory>> {
        let Some(existing) = self.db.get_continuity_memory(memory_id)? else {
            return Ok(None);
        };
        let next_content = resolution_note
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|note| {
                let clean_note = crate::continuity::collector::sanitize_text(note);
                format!("{} [Resolved: {}]", existing.content.trim(), clean_note)
            });

        let patch = UpdateContinuityMemoryRequest {
            content: next_content,
            status: Some(MemoryStatus::Resolved),
            ..Default::default()
        };
        self.update_memory(memory_id, patch).await
    }

    async fn list_entities(
        &self,
        zone: Option<ContextZone>,
        kind: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ContinuityEntity>> {
        let effective_limit = if limit == 0 { 50 } else { limit.clamp(1, 500) };
        let kind_filter = kind
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let fetch_limit = if kind_filter.is_some() {
            effective_limit.saturating_mul(3).clamp(50, 500)
        } else {
            effective_limit
        };
        self.db
            .read_blocking(move |db| {
                let mut entities = db.list_continuity_entities(zone, fetch_limit)?;
                if let Some(ref k_lower) = kind_filter {
                    entities.retain(|e| e.kind.eq_ignore_ascii_case(k_lower));
                }
                entities.truncate(effective_limit);
                Ok(entities)
            })
            .await
    }

    async fn get_continuity_brief(
        &self,
        zone: Option<ContextZone>,
        scope: Option<&str>,
    ) -> Result<ContinuityStateBrief> {
        let scope_owned = scope
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let last_maintenance_at = *self
            .last_maintenance_at
            .read()
            .map_err(|_| anyhow::anyhow!("last_maintenance_at rwlock poisoned"))?;

        self.db
            .read_blocking(move |db| {
                let counts_by_category = db.count_continuity_by_category(zone)?;
                let entities_count = db.count_continuity_entities(zone)?;
                let snapshots_count = db.count_continuity_snapshots(zone)?;

                let zone_list = zone.map(|z| vec![z]).unwrap_or_default();
                let scope_filter = scope_owned.as_deref();

                let mut open_loops = db.list_active_open_loops(&zone_list, 50)?;
                if let Some(sc) = scope_filter {
                    open_loops.retain(|m| m.scope.eq_ignore_ascii_case(sc) || m.scope == "global");
                }
                let active_open_loops_count = open_loops.len();
                let top_open_loops: Vec<ContinuityMemory> = open_loops.into_iter().take(8).collect();

                let mut recent_decisions = db.list_continuity_memories(&ContinuityQuery {
                    query: None,
                    categories: vec![MemoryCategory::Episodic],
                    zones: zone_list,
                    scopes: scope_filter.map(|s| vec![s.to_string()]).unwrap_or_default(),
                    statuses: vec![MemoryStatus::Active],
                    visibilities: Vec::new(),
                    limit: 12,
                })?;
                recent_decisions.truncate(8);

                let identity_zones: &[ContextZone] = match zone {
                    Some(ContextZone::Enterprise) => {
                        &[ContextZone::Enterprise, ContextZone::Global]
                    }
                    Some(ContextZone::Personal) => &[ContextZone::Personal, ContextZone::Global],
                    Some(ContextZone::Global) => &[ContextZone::Global],
                    None => &[
                        ContextZone::Global,
                        ContextZone::Enterprise,
                        ContextZone::Personal,
                    ],
                };
                let mut identity_parts: Vec<String> = Vec::new();
                for z in identity_zones {
                    let key = format!("identity:core:{}", z.as_str());
                    if let Some(snap) = db.get_continuity_snapshot(&key)? {
                        let trimmed = snap.content_md.trim();
                        if !trimmed.is_empty() {
                            identity_parts.push(trimmed.to_string());
                        }
                    }
                }
                let identity_summary = if identity_parts.is_empty() {
                    None
                } else {
                    Some(identity_parts.join("\n\n"))
                };

                let work_key = format!(
                    "work:active_state:{}",
                    zone.unwrap_or(ContextZone::Global).as_str()
                );
                let active_work_summary = db
                    .get_continuity_snapshot(&work_key)?
                    .or_else(|| {
                        db.list_continuity_snapshots(zone).ok().and_then(|snaps| {
                            snaps
                                .into_iter()
                                .find(|s| s.snapshot_key.starts_with("work:active_state:"))
                        })
                    })
                    .map(|s| s.content_md);

                Ok(ContinuityStateBrief {
                    zone,
                    counts_by_category,
                    active_open_loops_count,
                    entities_count,
                    snapshots_count,
                    identity_summary,
                    active_work_summary,
                    top_open_loops,
                    recent_decisions,
                    last_maintenance_at,
                })
            })
            .await
    }

    async fn preview_resolution(
        &self,
        req: ContinuityPreviewRequest,
    ) -> Result<ContinuityPreviewResponse> {
        let cfg = self.continuity_cfg();
        let zone = req
            .zone
            .unwrap_or_else(|| ContextZone::from_str_loose(&cfg.default_zone));
        let profile = req.profile.unwrap_or(InjectionProfile::OrchestratorFull);
        let budget = req
            .budget_tokens
            .unwrap_or_else(|| self.budget_for_profile(&cfg, profile));

        let ctx_req = ContextRequest {
            agent_id: req.agent_id.unwrap_or_else(|| "jarvis".to_string()),
            thread_id: req.thread_id,
            run_id: None,
            mission_id: None,
            user_prompt: req.prompt,
            working_directory: None,
            zone,
            allowed_zones: Vec::new(),
            allowed_scopes: Vec::new(),
            allowed_categories: Vec::new(),
            allowed_visibilities: Vec::new(),
            profile,
            budget_tokens: Some(budget),
            since_ts: None,
            dry_run: true,
        };

        let resolved = self.resolve_context(&ctx_req).await?;
        let rendered = injector::render_injection(&resolved, profile, budget, None);

        Ok(ContinuityPreviewResponse { resolved, rendered })
    }

    async fn list_run_provenance(&self, run_id: &str) -> Result<Vec<ContinuityInjectionRecord>> {
        let run_id_owned = run_id.to_string();
        self.db
            .read_blocking(move |db| db.list_continuity_injections_for_run(&run_id_owned))
            .await
    }

    async fn run_maintenance_tick(&self, sync_wiki: bool) -> Result<MaintenanceReport> {
        let cfg = self.continuity_cfg();
        let ran_at = Utc::now();

        if !cfg.enabled {
            return Ok(MaintenanceReport {
                decayed_count: 0,
                stale_loops_bumped: 0,
                snapshots_refreshed: 0,
                wiki_pages_synced: 0,
                ran_at,
            });
        }

        // Rate-limit salience decay + stale-loop bumping to at most once per 24 hours so
        // frequent maintenance ticks (e.g. every 15 minutes) do not compound decay repeatedly.
        let (should_run_decay, prev_decay_at) = {
            let mut guard = self
                .last_decay_run_at
                .lock()
                .map_err(|_| anyhow::anyhow!("last_decay_run_at mutex poisoned"))?;
            let due = match *guard {
                Some(last) => ran_at.signed_duration_since(last) >= chrono::Duration::hours(24),
                None => true,
            };
            let prev = *guard;
            if due {
                *guard = Some(ran_at);
            }
            (due, prev)
        };

        let (decayed_count, stale_loops_bumped) = if should_run_decay {
            match self
                .db
                .apply_continuity_decay_batch(0.96, cfg.open_loop_stale_days, 0.15)
            {
                Ok(res) => res,
                Err(err) => {
                    if let Ok(mut guard) = self.last_decay_run_at.lock() {
                        *guard = prev_decay_at;
                    }
                    return Err(err);
                }
            }
        } else {
            (0, 0)
        };

        let snapshots_refreshed =
            summarizer::refresh_snapshots(&self.db, self.llm.as_deref(), &cfg).await?;

        let wiki_pages_synced = if sync_wiki && cfg.wiki_sync_enabled {
            let db = Arc::clone(&self.db);
            let wiki = Arc::clone(&self.wiki);
            let cfg_clone = cfg.clone();
            tokio::task::spawn_blocking(move || {
                summarizer::sync_to_wiki(&db, wiki.as_ref(), &cfg_clone)
            })
            .await
            .map_err(|err| anyhow::anyhow!("continuity wiki sync task failed: {err}"))??
        } else {
            0
        };

        {
            let mut guard = self
                .last_maintenance_at
                .write()
                .map_err(|_| anyhow::anyhow!("last_maintenance_at rwlock poisoned"))?;
            *guard = Some(ran_at);
        }

        if snapshots_refreshed > 0 || wiki_pages_synced > 0 {
            self.emit_bus_event(
                "continuity.snapshot.refreshed",
                EventKind::ContinuitySnapshotRefreshed,
                None,
                None,
                None,
                None,
                json!({
                    "decayed_count": decayed_count,
                    "stale_loops_bumped": stale_loops_bumped,
                    "snapshots_refreshed": snapshots_refreshed,
                    "wiki_pages_synced": wiki_pages_synced,
                    "ran_at": ran_at.to_rfc3339(),
                }),
            );
        }

        Ok(MaintenanceReport {
            decayed_count,
            stale_loops_bumped,
            snapshots_refreshed,
            wiki_pages_synced,
            ran_at,
        })
    }
}
