use crate::continuity::temporal::{build_temporal_cue, recency_score, urgency_score};
use crate::db::{Database, TaskQueryFilter};
use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use jarvis_core::{
    infer_scope_from_context, ContextRequest, ContextZone, ContinuityConfig, ContinuityEntity,
    ContinuityMemory, ContinuityQuery, ContinuitySnapshot, InjectionProfile, LiveOperationalSummary,
    MemoryCategory, MemoryStatus, MemoryVisibility, ResolvedContext, ScoredMemory,
};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

/// Hot-path deterministic multi-signal context resolver (zero LLM calls).
///
/// Enforces strict zone, scope, category, and visibility boundaries, combines FTS5 BM25 +
/// 1-hop entity graph overlap + temporal recency/urgency + salience/pinned boosts,
/// overlays live operational state from SQLite, and loads relevant materialized snapshots.
pub fn resolve_context(
    db: &Database,
    req: &ContextRequest,
    cfg: &ContinuityConfig,
) -> Result<ResolvedContext> {
    let started = Instant::now();
    let now = Utc::now();

    let effective_zones = resolve_effective_zones(req);
    let effective_categories = resolve_effective_categories(req);
    let effective_visibilities = resolve_effective_visibilities(req);
    let inferred_scope = infer_scope_from_context(req.working_directory.as_deref(), &json!({}));

    let allow_goals = effective_categories.is_empty()
        || effective_categories.contains(&MemoryCategory::Goal);

    // 1. Candidate map: memory_id -> (memory, fts_score, entity_names)
    let mut candidates: HashMap<String, (ContinuityMemory, f32, Vec<String>)> = HashMap::new();

    // Signal A: FTS5 BM25 search
    if !req.user_prompt.trim().is_empty() {
        let fts_hits = db.fts_search_continuity_memories(&req.user_prompt, &effective_zones, 60)?;
        for (mem, fts_score) in fts_hits {
            if passes_boundaries(
                &mem,
                &effective_zones,
                &req.allowed_scopes,
                &effective_categories,
                &effective_visibilities,
            ) {
                candidates.insert(mem.id.clone(), (mem, fts_score, Vec::new()));
            }
        }
    }

    // Signal B: 1-hop Entity Graph overlap
    let entity_query_text = match req.working_directory.as_deref() {
        Some(wd) if !wd.trim().is_empty() => format!("{} {wd}", req.user_prompt),
        _ => req.user_prompt.clone(),
    };
    let matched_entities: Vec<ContinuityEntity> = if !entity_query_text.trim().is_empty() {
        db.find_entities_matching_text(&entity_query_text, &effective_zones, 15)?
    } else {
        Vec::new()
    };

    if !matched_entities.is_empty() {
        let ent_name_by_id: HashMap<String, String> = matched_entities
            .iter()
            .map(|e| (e.id.clone(), e.name.clone()))
            .collect();
        let ent_ids: Vec<String> = matched_entities.iter().map(|e| e.id.clone()).collect();
        let linked_map = db.find_memory_ids_linked_to_entities(&ent_ids)?;

        let mut extra_fetches = 0usize;
        for (mem_id, linked_ent_ids) in linked_map {
            let names: Vec<String> = linked_ent_ids
                .iter()
                .filter_map(|eid| ent_name_by_id.get(eid).cloned())
                .collect();
            if let Some(entry) = candidates.get_mut(&mem_id) {
                for n in names {
                    if !entry.2.contains(&n) {
                        entry.2.push(n);
                    }
                }
            } else if extra_fetches < 25 {
                extra_fetches += 1;
                if let Ok(Some(mem)) = db.get_continuity_memory(&mem_id) {
                    if passes_boundaries(
                        &mem,
                        &effective_zones,
                        &req.allowed_scopes,
                        &effective_categories,
                        &effective_visibilities,
                    ) {
                        candidates.insert(mem.id.clone(), (mem, 0.0, names));
                    }
                }
            }
        }
    }

    // Signal C: Active Open Loops
    let raw_open_loops = if allow_goals {
        db.list_active_open_loops(&effective_zones, 25)?
            .into_iter()
            .filter(|m| {
                passes_boundaries(
                    m,
                    &effective_zones,
                    &req.allowed_scopes,
                    &effective_categories,
                    &effective_visibilities,
                )
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    for loop_mem in &raw_open_loops {
        candidates
            .entry(loop_mem.id.clone())
            .or_insert_with(|| (loop_mem.clone(), 0.0, Vec::new()));
    }

    // Signal D: High-salience / pinned baseline memories
    let baseline = db.list_continuity_memories(&ContinuityQuery {
        query: None,
        categories: effective_categories.clone(),
        zones: effective_zones.clone(),
        scopes: Vec::new(),
        statuses: vec![MemoryStatus::Active],
        visibilities: effective_visibilities.clone(),
        limit: 30,
    })?;
    for mem in baseline {
        if passes_boundaries(
            &mem,
            &effective_zones,
            &req.allowed_scopes,
            &effective_categories,
            &effective_visibilities,
        ) {
            candidates
                .entry(mem.id.clone())
                .or_insert_with(|| (mem, 0.0, Vec::new()));
        }
    }

    // 2. Score and rank candidates
    let mut scored_memories: Vec<ScoredMemory> = Vec::new();
    let mut scored_open_loops: Vec<ScoredMemory> = Vec::new();

    for (_, (mem, fts_score, matched_ent_names)) in candidates {
        let scored = score_memory(
            mem,
            fts_score,
            matched_ent_names,
            &inferred_scope,
            now,
            cfg.open_loop_stale_days,
        );
        if scored.memory.category == MemoryCategory::Goal {
            scored_open_loops.push(scored);
        } else {
            scored_memories.push(scored);
        }
    }

    sort_scored_desc(&mut scored_memories);
    sort_scored_desc(&mut scored_open_loops);

    scored_memories.truncate(24);
    scored_open_loops.truncate(12);

    // 3. Authoritative live operational overlay (omitted for SwarmWorkerMinimal)
    let live_overlay = if req.profile == InjectionProfile::SwarmWorkerMinimal {
        LiveOperationalSummary::default()
    } else {
        load_live_overlay(db, now)
    };

    // 4. Materialized rolling snapshots matching boundaries
    let snapshots = load_relevant_snapshots(
        db,
        req,
        &effective_zones,
        &inferred_scope,
    )?;

    // 5. Temporal cue
    let last_interaction_ts = req
        .thread_id
        .as_deref()
        .and_then(|tid| db.last_injection_time_for_thread(tid).ok().flatten());
    let temporal = build_temporal_cue(
        now,
        last_interaction_ts,
        &raw_open_loops,
        cfg.open_loop_stale_days,
    );

    // 6. Best-effort access touch for returned memories
    if !req.dry_run {
        let touched_ids: Vec<String> = scored_memories
            .iter()
            .take(12)
            .chain(scored_open_loops.iter().take(8))
            .map(|s| s.memory.id.clone())
            .collect();
        if !touched_ids.is_empty() {
            let _ = db.touch_continuity_memories(&touched_ids);
        }
    }

    let resolution_ms = started.elapsed().as_millis() as u64;

    Ok(ResolvedContext {
        profile: req.profile,
        zone: req.zone,
        temporal,
        snapshots,
        memories: scored_memories,
        open_loops: scored_open_loops,
        entities: matched_entities,
        live_overlay,
        resolution_ms,
    })
}

/// Multi-signal scored recall for explicit `jarvis_continuity_recall` / API queries.
pub fn recall_scored(
    db: &Database,
    query: &ContinuityQuery,
    open_loop_stale_days: u32,
) -> Result<Vec<ScoredMemory>> {
    let now = Utc::now();
    let limit = if query.limit == 0 {
        25
    } else {
        query.limit.clamp(1, 200)
    };
    let statuses = if query.statuses.is_empty() {
        vec![MemoryStatus::Active]
    } else {
        query.statuses.clone()
    };
    let active_only = statuses.len() == 1 && statuses[0] == MemoryStatus::Active;

    let mut candidates: HashMap<String, (ContinuityMemory, f32, Vec<String>)> = HashMap::new();

    if let Some(q) = query.query.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if active_only {
            for (mem, fts_score) in
                db.fts_search_continuity_memories(q, &query.zones, limit.saturating_mul(2).max(30))?
            {
                if matches_query_filters(&mem, query, &statuses) {
                    candidates.insert(mem.id.clone(), (mem, fts_score, Vec::new()));
                }
            }
        }

        // 1-hop entity matches
        let entities = db.find_entities_matching_text(q, &query.zones, 10)?;
        if !entities.is_empty() {
            let ent_names: HashMap<String, String> = entities
                .iter()
                .map(|e| (e.id.clone(), e.name.clone()))
                .collect();
            let ent_ids: Vec<String> = entities.iter().map(|e| e.id.clone()).collect();
            let links = db.find_memory_ids_linked_to_entities(&ent_ids)?;
            let mut extra = 0usize;
            for (mem_id, eids) in links {
                let names: Vec<String> = eids
                    .iter()
                    .filter_map(|id| ent_names.get(id).cloned())
                    .collect();
                if let Some(entry) = candidates.get_mut(&mem_id) {
                    for n in names {
                        if !entry.2.contains(&n) {
                            entry.2.push(n);
                        }
                    }
                } else if extra < 25 {
                    extra += 1;
                    if let Ok(Some(mem)) = db.get_continuity_memory(&mem_id) {
                        if matches_query_filters(&mem, query, &statuses) {
                            candidates.insert(mem.id.clone(), (mem, 0.0, names));
                        }
                    }
                }
            }
        }
    }

    // Fallback / non-empty list fill when query is empty or non-active statuses are requested
    if candidates.is_empty() || query.query.as_deref().map_or(true, |q| q.trim().is_empty()) {
        let mut list_q = query.clone();
        list_q.statuses = statuses.clone();
        list_q.limit = limit;
        for mem in db.list_continuity_memories(&list_q)? {
            candidates
                .entry(mem.id.clone())
                .or_insert_with(|| (mem, 0.0, Vec::new()));
        }
    }

    let mut scored: Vec<ScoredMemory> = candidates
        .into_values()
        .map(|(mem, fts_score, matched_entities)| {
            score_memory(mem, fts_score, matched_entities, "global", now, open_loop_stale_days)
        })
        .collect();
    sort_scored_desc(&mut scored);
    scored.truncate(limit);
    Ok(scored)
}

fn score_memory(
    mem: ContinuityMemory,
    fts_score: f32,
    matched_entities: Vec<String>,
    inferred_scope: &str,
    now: DateTime<Utc>,
    open_loop_stale_days: u32,
) -> ScoredMemory {
    let fts = fts_score.clamp(0.0, 1.0);
    let entity = ((matched_entities.len() as f32) * 0.55).clamp(0.0, 1.0);
    let recency = recency_score(&mem, now);
    let salience = (mem.salience * 0.75 + mem.confidence * 0.25 + if mem.pinned { 0.22 } else { 0.0 })
        .clamp(0.0, 1.0);
    let urgency = urgency_score(&mem, now, open_loop_stale_days);

    let scope_bonus = if inferred_scope != "global" && mem.scope.eq_ignore_ascii_case(inferred_scope)
    {
        0.14
    } else {
        0.0
    };
    let pinned_bonus = if mem.pinned { 0.14 } else { 0.0 };

    let total = if mem.category == MemoryCategory::Goal {
        0.24 * fts
            + 0.16 * entity
            + 0.12 * recency
            + 0.18 * salience
            + 0.30 * urgency
            + scope_bonus
            + pinned_bonus
    } else {
        0.38 * fts
            + 0.22 * entity
            + 0.16 * recency
            + 0.24 * salience
            + scope_bonus
            + pinned_bonus
    };

    ScoredMemory {
        memory: mem,
        score: total,
        fts_score: fts,
        entity_score: entity,
        recency_score: recency,
        salience_score: salience,
        urgency_score: urgency,
        matched_entities,
    }
}

fn sort_scored_desc(items: &mut [ScoredMemory]) {
    items.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.memory.pinned.cmp(&a.memory.pinned))
            .then_with(|| b.memory.updated_at.cmp(&a.memory.updated_at))
    });
}

fn resolve_effective_zones(req: &ContextRequest) -> Vec<ContextZone> {
    let mut zones: Vec<ContextZone> = if req.allowed_zones.is_empty() {
        match req.zone {
            ContextZone::Enterprise => vec![ContextZone::Enterprise, ContextZone::Global],
            ContextZone::Personal => vec![ContextZone::Personal, ContextZone::Global],
            ContextZone::Global => vec![ContextZone::Global],
        }
    } else {
        req.allowed_zones.clone()
    };

    // Enforce active zone isolation so Enterprise never leaks Personal and vice versa
    match req.zone {
        ContextZone::Enterprise => {
            zones.retain(|z| *z != ContextZone::Personal);
            if !zones.contains(&ContextZone::Enterprise) {
                zones.push(ContextZone::Enterprise);
            }
        }
        ContextZone::Personal => {
            zones.retain(|z| *z != ContextZone::Enterprise);
            if !zones.contains(&ContextZone::Personal) {
                zones.push(ContextZone::Personal);
            }
        }
        ContextZone::Global => {}
    }

    // Hard boundary: SwarmWorkerMinimal NEVER sees Personal zone
    if req.profile == InjectionProfile::SwarmWorkerMinimal {
        zones.retain(|z| *z != ContextZone::Personal);
        if zones.is_empty() {
            zones.push(ContextZone::Global);
        }
    }

    dedup_vec(zones)
}

fn resolve_effective_categories(req: &ContextRequest) -> Vec<MemoryCategory> {
    if req.profile == InjectionProfile::SwarmWorkerMinimal {
        let mut cats: Vec<MemoryCategory> = if req.allowed_categories.is_empty() {
            vec![MemoryCategory::Semantic, MemoryCategory::Procedural]
        } else {
            req.allowed_categories
                .iter()
                .copied()
                .filter(|c| matches!(c, MemoryCategory::Semantic | MemoryCategory::Procedural))
                .collect()
        };
        if cats.is_empty() {
            cats = vec![MemoryCategory::Semantic, MemoryCategory::Procedural];
        }
        return dedup_vec(cats);
    }

    dedup_vec(req.allowed_categories.clone())
}

fn resolve_effective_visibilities(req: &ContextRequest) -> Vec<MemoryVisibility> {
    if req.profile == InjectionProfile::SwarmWorkerMinimal {
        // Hard boundary: SwarmWorkerMinimal ONLY sees Workforce visibility
        return vec![MemoryVisibility::Workforce];
    }

    if !req.allowed_visibilities.is_empty() {
        return dedup_vec(req.allowed_visibilities.clone());
    }

    match req.profile {
        InjectionProfile::SpecialistScoped => {
            vec![MemoryVisibility::Workforce, MemoryVisibility::SpecialistOnly]
        }
        InjectionProfile::SwarmWorkerMinimal => vec![MemoryVisibility::Workforce],
        InjectionProfile::OrchestratorFull
        | InjectionProfile::OrchestratorDelta
        | InjectionProfile::SpokenExecutive => {
            vec![MemoryVisibility::Orchestrator, MemoryVisibility::Workforce]
        }
    }
}

fn passes_boundaries(
    mem: &ContinuityMemory,
    allowed_zones: &[ContextZone],
    allowed_scopes: &[String],
    allowed_categories: &[MemoryCategory],
    allowed_visibilities: &[MemoryVisibility],
) -> bool {
    if mem.status != MemoryStatus::Active {
        return false;
    }
    if !allowed_zones.is_empty() && !allowed_zones.contains(&mem.zone) {
        return false;
    }
    if !allowed_categories.is_empty() && !allowed_categories.contains(&mem.category) {
        return false;
    }
    if !allowed_visibilities.is_empty() && !allowed_visibilities.contains(&mem.visibility) {
        return false;
    }
    if !scope_matches(&mem.scope, allowed_scopes) {
        return false;
    }
    true
}

fn matches_query_filters(
    mem: &ContinuityMemory,
    query: &ContinuityQuery,
    statuses: &[MemoryStatus],
) -> bool {
    if !statuses.is_empty() && !statuses.contains(&mem.status) {
        return false;
    }
    if !query.categories.is_empty() && !query.categories.contains(&mem.category) {
        return false;
    }
    if !query.zones.is_empty() && !query.zones.contains(&mem.zone) {
        return false;
    }
    if !query.visibilities.is_empty() && !query.visibilities.contains(&mem.visibility) {
        return false;
    }
    if !query.scopes.is_empty() && !scope_matches(&mem.scope, &query.scopes) {
        return false;
    }
    true
}

fn scope_matches(mem_scope: &str, allowed_scopes: &[String]) -> bool {
    if allowed_scopes.is_empty() {
        return true;
    }
    if mem_scope.eq_ignore_ascii_case("global") {
        return true;
    }
    for pattern in allowed_scopes {
        let p = pattern.trim();
        if p.is_empty() || p == "*" || p.eq_ignore_ascii_case("all") {
            return true;
        }
        if let Some(prefix) = p.strip_suffix('*') {
            if mem_scope
                .to_ascii_lowercase()
                .starts_with(&prefix.to_ascii_lowercase())
            {
                return true;
            }
        } else if mem_scope.eq_ignore_ascii_case(p) {
            return true;
        }
    }
    false
}

fn load_live_overlay(db: &Database, now: DateTime<Utc>) -> LiveOperationalSummary {
    let mut overlay = LiveOperationalSummary::default();

    let soon_cutoff = now + Duration::hours(48);
    if let Ok((open_tasks, summary)) = db.list_tasks(&TaskQueryFilter {
        status: Some("open".to_string()),
        limit: Some(50),
        ..Default::default()
    }) {
        overlay.open_tasks_count = summary.open;
        for task in open_tasks {
            if let Some(due) = task.due_at {
                if due < now {
                    if overlay.overdue_tasks.len() < 5 {
                        overlay.overdue_tasks.push(task.title);
                    }
                } else if due <= soon_cutoff && overlay.due_soon_tasks.len() < 5 {
                    overlay.due_soon_tasks.push(task.title);
                }
            }
        }
    }

    if let Ok(missions) = db.list_active_missions(8) {
        overlay.active_missions = missions
            .into_iter()
            .take(5)
            .map(|m| format!("{} [{}]", m.title, m.status.as_str()))
            .collect();
    }

    if let Ok(count) = db.count_pending_approvals() {
        overlay.pending_approvals_count = count;
    }

    if let Ok(clars) = db.list_clarifications(true) {
        overlay.pending_clarifications_count = clars.len();
    }

    overlay
}

fn parse_project_snapshot_zone(snapshot_key: &str) -> Option<(&str, &str)> {
    let rest = snapshot_key.strip_prefix("project:")?;
    let (maybe_zone, slug) = rest.split_once(':')?;
    if matches!(maybe_zone, "global" | "enterprise" | "personal") && !slug.is_empty() {
        Some((maybe_zone, slug))
    } else {
        None
    }
}

fn load_relevant_snapshots(
    db: &Database,
    req: &ContextRequest,
    effective_zones: &[ContextZone],
    inferred_scope: &str,
) -> Result<Vec<ContinuitySnapshot>> {
    let all = db.list_continuity_snapshots(None)?;
    let partitioned_project_scopes: HashSet<(ContextZone, String)> = all
        .iter()
        .filter(|s| {
            parse_project_snapshot_zone(&s.snapshot_key)
                .map(|(z, _)| z == s.zone.as_str())
                .unwrap_or(false)
        })
        .map(|s| (s.zone, s.scope.to_ascii_lowercase()))
        .collect();

    let mut selected = Vec::new();

    for snap in all {
        if !effective_zones.contains(&snap.zone) {
            continue;
        }
        if !scope_matches(&snap.scope, &req.allowed_scopes) {
            continue;
        }

        // Never load legacy unpartitioned `identity:core` (could mix Personal + Enterprise).
        // For partitioned `identity:core:<zone>` and `work:active_state:<zone>`, require key zone == row zone.
        if snap.snapshot_key == "identity:core" {
            continue;
        }
        if let Some(zone_suffix) = snap.snapshot_key.strip_prefix("identity:core:") {
            if zone_suffix != snap.zone.as_str() {
                continue;
            }
        }
        if let Some(zone_suffix) = snap.snapshot_key.strip_prefix("work:active_state:") {
            if zone_suffix != snap.zone.as_str() {
                continue;
            }
        }
        if snap.snapshot_key.starts_with("project:") {
            if let Some((key_zone, _)) = parse_project_snapshot_zone(&snap.snapshot_key) {
                if key_zone != snap.zone.as_str() {
                    continue;
                }
            } else if partitioned_project_scopes
                .contains(&(snap.zone, snap.scope.to_ascii_lowercase()))
            {
                // Prefer the zone-partitioned snapshot when both exist during migration.
                continue;
            }
        }

        // Strict isolation for swarm workers and specialists
        match req.profile {
            InjectionProfile::SwarmWorkerMinimal => {
                if snap.zone == ContextZone::Personal
                    || !snap.snapshot_key.starts_with("project:")
                {
                    continue;
                }
                if inferred_scope != "global" && !snap.scope.eq_ignore_ascii_case(inferred_scope) {
                    continue;
                }
            }
            InjectionProfile::SpecialistScoped => {
                if snap.snapshot_key == "identity:core"
                    || snap.snapshot_key.starts_with("identity:core:")
                {
                    continue;
                }
            }
            InjectionProfile::OrchestratorDelta => {
                if let Some(since) = req.since_ts {
                    if snap.updated_at < since {
                        continue;
                    }
                }
            }
            InjectionProfile::OrchestratorFull | InjectionProfile::SpokenExecutive => {}
        }

        // Keep only project snapshot matching current directory if working_directory is set
        if snap.snapshot_key.starts_with("project:")
            && inferred_scope != "global"
            && !snap.scope.eq_ignore_ascii_case(inferred_scope)
        {
            continue;
        }

        selected.push(snap);
    }

    // Order: identity:core:* -> work:active_state:* -> project:*
    // Within each category, prioritize the active session zone before Global.
    selected.sort_by(|a, b| {
        let kind_rank = |k: &str| -> u8 {
            if k.starts_with("identity:core:") {
                0
            } else if k.starts_with("work:active_state:") {
                1
            } else {
                2
            }
        };
        let zone_rank = |z: ContextZone| -> u8 {
            if z == req.zone {
                0
            } else {
                1
            }
        };
        kind_rank(&a.snapshot_key)
            .cmp(&kind_rank(&b.snapshot_key))
            .then_with(|| zone_rank(a.zone).cmp(&zone_rank(b.zone)))
            .then_with(|| a.snapshot_key.cmp(&b.snapshot_key))
    });
    selected.truncate(6);
    Ok(selected)
}

fn dedup_vec<T: Eq + std::hash::Hash + Copy>(items: Vec<T>) -> Vec<T> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        if seen.insert(item) {
            out.push(item);
        }
    }
    out
}
