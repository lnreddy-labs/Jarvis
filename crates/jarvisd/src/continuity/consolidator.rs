use crate::continuity::collector::{is_secret_only_text, sanitize_text, NormalizedSignal};
use crate::continuity::extractor::{
    extract_entities_from_text, ExtractedEntityCandidate, ExtractedMemoryCandidate, ExtractionBatch,
};
use crate::db::Database;
use anyhow::Result;
use jarvis_core::{
    ContextZone, ContinuityEntity, ContinuityMemory, ContinuityQuery, MemoryCategory, MemoryStatus,
    UpdateContinuityMemoryRequest, UpsertContinuityMemory,
};
use std::collections::HashSet;

#[derive(Debug, Clone, Default)]
pub struct ConsolidationStats {
    pub memories_created: usize,
    pub memories_updated: usize,
    pub memories_superseded: usize,
    pub entities_linked: usize,
    pub loops_resolved: usize,
}

/// Consolidate an extracted batch of memories, entities, and loop resolutions into SQLite:
/// - Auto-resolves open loops indicated as complete
/// - Upserts entities
/// - Deduplicates / reinforces compatible memories (`evidence_count` + `salience`)
/// - Detects contradictions and performs bi-temporal supersession (`valid_to`, `superseded_by_id`)
/// - Links memory <-> entity edges (`about`, `mentions`, `supersedes`)
/// - Marks affected materialized snapshots stale
pub fn consolidate_extraction(
    db: &Database,
    signal: &NormalizedSignal,
    batch: ExtractionBatch,
) -> Result<ConsolidationStats> {
    let mut stats = ConsolidationStats::default();

    // 1. Auto-resolve matching active open loops
    if !batch.resolved_loop_titles.is_empty() {
        let zones = if signal.zone == ContextZone::Global {
            vec![ContextZone::Global]
        } else {
            vec![signal.zone, ContextZone::Global]
        };
        let active_loops = db.list_active_open_loops(&zones, 100)?;
        for resolved_hint in &batch.resolved_loop_titles {
            if let Some(matched) = find_matching_open_loop(&active_loops, resolved_hint) {
                let note = format!("Auto-resolved by signal `{}`.", signal.source_kind);
                let updated_content = if matched.content.contains(&note) {
                    matched.content.clone()
                } else {
                    format!("{} [{}]", matched.content.trim(), note)
                };
                let patch = UpdateContinuityMemoryRequest {
                    content: Some(updated_content),
                    status: Some(MemoryStatus::Resolved),
                    ..Default::default()
                };
                if db.update_continuity_memory(&matched.id, &patch)?.is_some() {
                    stats.loops_resolved += 1;
                    stats.memories_updated += 1;
                }
            }
        }
    }

    // 2. Upsert extracted entities
    let mut upserted_entities: Vec<ContinuityEntity> = Vec::new();
    for ent in &batch.entities {
        if let Ok(saved) = db.upsert_continuity_entity(
            &ent.slug,
            &ent.kind,
            &ent.name,
            &ent.aliases,
            signal.zone,
            &signal.scope,
            &ent.summary,
        ) {
            upserted_entities.push(saved);
        }
    }

    // 3. Consolidate each memory candidate
    let mut touched_identity = false;
    for cand in batch.memories {
        let clean_title = sanitize_text(&cand.title).trim().to_string();
        let clean_content = sanitize_text(&cand.content).trim().to_string();
        if clean_title.is_empty() || clean_content.is_empty() {
            continue;
        }
        if is_secret_only_text(&cand.content, &clean_content)
            || is_secret_only_text(&cand.title, &clean_title)
        {
            continue;
        }

        if cand.category == MemoryCategory::Identity {
            touched_identity = true;
        }

        // Check for contradiction / supersession first
        let contradicted = find_contradicted_memory(
            db,
            &cand,
            &clean_title,
            &clean_content,
            signal.zone,
            &signal.scope,
        )?;

        let persisted: ContinuityMemory = if let Some(old_mem) = contradicted {
            let upsert = candidate_to_upsert(cand, clean_title, clean_content, signal);
            let created = db.insert_continuity_memory(&upsert)?;
            let _ = db.supersede_continuity_memory(&old_mem.id, &created.id)?;
            let _ = db.add_continuity_edge(
                "memory",
                &created.id,
                "supersedes",
                "memory",
                &old_mem.id,
                1.0,
            );
            stats.memories_created += 1;
            stats.memories_superseded += 1;
            created
        } else if let Some(existing) =
            db.find_similar_active_memory(cand.category, signal.zone, &signal.scope, &clean_title)?
        {
            if is_contradictory_replacement(&existing, &clean_content, cand.supersedes_hint.as_deref()) {
                let upsert = candidate_to_upsert(cand, clean_title, clean_content, signal);
                let created = db.insert_continuity_memory(&upsert)?;
                let _ = db.supersede_continuity_memory(&existing.id, &created.id)?;
                let _ = db.add_continuity_edge(
                    "memory",
                    &created.id,
                    "supersedes",
                    "memory",
                    &existing.id,
                    1.0,
                );
                stats.memories_created += 1;
                stats.memories_superseded += 1;
                created
            } else {
                // Reinforce existing memory with higher evidence & salience
                let merged_content = if clean_content.len() > existing.content.len() + 12 {
                    Some(clean_content.as_str())
                } else {
                    None
                };
                let updated = db
                    .reinforce_continuity_memory(&existing.id, merged_content, &cand.tags, 0.06)?
                    .unwrap_or(existing);
                stats.memories_updated += 1;
                updated
            }
        } else {
            let upsert = candidate_to_upsert(cand, clean_title, clean_content, signal);
            let created = db.insert_continuity_memory(&upsert)?;
            stats.memories_created += 1;
            created
        };

        // 4. Link memory to matching entities
        stats.entities_linked += link_memory_to_entities(db, &persisted, &upserted_entities);
    }

    // 5. Mark affected snapshots stale
    if stats.memories_created > 0 || stats.memories_updated > 0 || stats.memories_superseded > 0 {
        let _ = db.mark_snapshots_stale(Some(signal.zone), None);
        if touched_identity || signal.zone == ContextZone::Global {
            let _ = db.mark_snapshots_stale(Some(ContextZone::Global), None);
        }
        if signal.scope != "global" {
            let _ = db.mark_snapshots_stale(None, Some(&signal.scope));
        }
    }

    Ok(stats)
}

/// Extract entities from an explicitly remembered memory and link them via graph edges.
pub fn extract_and_link_entities_for_memory(
    db: &Database,
    mem: &ContinuityMemory,
) -> usize {
    let combined = format!("{}\n{}", mem.title, mem.content);
    let candidates: Vec<ExtractedEntityCandidate> = extract_entities_from_text(&combined, &mem.scope);
    let mut entities = Vec::new();
    for ent in candidates {
        if let Ok(saved) = db.upsert_continuity_entity(
            &ent.slug,
            &ent.kind,
            &ent.name,
            &ent.aliases,
            mem.zone,
            &mem.scope,
            &ent.summary,
        ) {
            entities.push(saved);
        }
    }
    link_memory_to_entities(db, mem, &entities)
}

fn link_memory_to_entities(
    db: &Database,
    mem: &ContinuityMemory,
    entities: &[ContinuityEntity],
) -> usize {
    let hay = format!(
        "{} {} {} {}",
        mem.title,
        mem.content,
        mem.scope,
        mem.tags.join(" ")
    )
    .to_ascii_lowercase();

    let mut linked = 0usize;
    for ent in entities {
        let matches = ent.kind == "project" && mem.scope.eq_ignore_ascii_case(&format!("project:{}", ent.slug))
            || hay.contains(&ent.name.to_ascii_lowercase())
            || hay.contains(&ent.slug.to_ascii_lowercase())
            || ent
                .aliases
                .iter()
                .any(|a| a.len() >= 2 && hay.contains(&a.to_ascii_lowercase()));

        if !matches {
            continue;
        }

        let relation = match ent.kind.as_str() {
            "project" | "repo" | "ticket" | "pr" => "about",
            _ => "mentions",
        };
        if db
            .add_continuity_edge("memory", &mem.id, relation, "entity", &ent.id, 1.0)
            .is_ok()
        {
            linked += 1;
        }
    }
    linked
}

fn candidate_to_upsert(
    cand: ExtractedMemoryCandidate,
    title: String,
    content: String,
    signal: &NormalizedSignal,
) -> UpsertContinuityMemory {
    UpsertContinuityMemory {
        category: cand.category,
        subtype: cand.subtype,
        zone: signal.zone,
        scope: signal.scope.clone(),
        visibility: cand.visibility,
        title,
        content,
        tags: cand.tags,
        structured: Some(serde_json::json!({
            "signal_event_id": signal.event_id,
            "agent_id": signal.agent_id,
        })),
        pinned: Some(cand.pinned),
        confidence: Some(cand.confidence),
        salience: Some(cand.salience),
        due_at: cand.due_at,
        source_kind: Some(signal.source_kind.clone()),
        source_thread_id: signal.thread_id.clone(),
        source_run_id: signal.run_id.clone(),
        source_mission_id: signal.mission_id.clone(),
        wiki_path: None,
        supersedes_id: None,
    }
}

fn find_contradicted_memory(
    db: &Database,
    cand: &ExtractedMemoryCandidate,
    new_title: &str,
    new_content: &str,
    zone: ContextZone,
    scope: &str,
) -> Result<Option<ContinuityMemory>> {
    let hint = cand.supersedes_hint.as_deref().map(str::trim).filter(|s| !s.is_empty());

    // Only run contradiction search when an explicit supersedes hint exists OR for decisions/preferences
    if hint.is_none()
        && !matches!(
            cand.category,
            MemoryCategory::Episodic | MemoryCategory::Identity | MemoryCategory::Semantic
        )
    {
        return Ok(None);
    }

    let existing = db.list_continuity_memories(&ContinuityQuery {
        categories: vec![cand.category],
        zones: vec![zone],
        scopes: vec![scope.to_string()],
        statuses: vec![MemoryStatus::Active],
        limit: 80,
        ..Default::default()
    })?;

    if let Some(hint_str) = hint {
        let hint_lower = hint_str.to_ascii_lowercase();
        let hint_tokens = significant_tokens(&hint_lower);
        let new_tokens = significant_tokens(&format!("{new_title} {new_content}"));

        let mut best: Option<(f32, ContinuityMemory)> = None;
        for mem in existing {
            let old_text = format!("{} {}", mem.title, mem.content).to_ascii_lowercase();
            let direct_hit = old_text.contains(&hint_lower);
            let old_tokens = significant_tokens(&old_text);
            let hint_overlap = if hint_tokens.is_empty() {
                0.0
            } else {
                hint_tokens.intersection(&old_tokens).count() as f32 / hint_tokens.len() as f32
            };
            let topic_overlap = token_overlap_ratio(&old_tokens, &new_tokens);

            if direct_hit || hint_overlap >= 0.5 {
                let score = if direct_hit { 1.0 } else { hint_overlap } + topic_overlap * 0.5;
                if best.as_ref().map_or(true, |(b, _)| score > *b) {
                    best = Some((score, mem));
                }
            }
        }
        if let Some((_, matched)) = best {
            return Ok(Some(matched));
        }
    }

    // Secondary check: same subtype + high topic overlap with replacement language
    let new_lower = new_content.to_ascii_lowercase();
    let has_change_cue = contains_change_language(&new_lower);
    if !has_change_cue {
        return Ok(None);
    }

    let new_tokens = significant_tokens(&format!("{new_title} {new_content}"));
    for mem in db.list_continuity_memories(&ContinuityQuery {
        categories: vec![cand.category],
        zones: vec![zone],
        scopes: vec![scope.to_string()],
        statuses: vec![MemoryStatus::Active],
        limit: 50,
        ..Default::default()
    })? {
        if !mem.subtype.is_empty() && !cand.subtype.is_empty() && mem.subtype != cand.subtype {
            continue;
        }
        let old_tokens = significant_tokens(&format!("{} {}", mem.title, mem.content));
        let overlap = token_overlap_ratio(&old_tokens, &new_tokens);
        if overlap >= 0.35 && old_tokens != new_tokens {
            return Ok(Some(mem));
        }
    }

    Ok(None)
}

fn is_contradictory_replacement(
    existing: &ContinuityMemory,
    new_content: &str,
    supersedes_hint: Option<&str>,
) -> bool {
    if supersedes_hint.is_some() {
        return true;
    }
    let new_lower = new_content.to_ascii_lowercase();
    if contains_change_language(&new_lower) {
        return true;
    }
    // For decisions/preferences with the same title but materially different content, supersede
    if matches!(
        existing.category,
        MemoryCategory::Episodic | MemoryCategory::Identity
    ) {
        let old_tokens = significant_tokens(&existing.content);
        let new_tokens = significant_tokens(new_content);
        let jaccard = jaccard_sets(&old_tokens, &new_tokens);
        if !old_tokens.is_empty() && !new_tokens.is_empty() && jaccard < 0.40 {
            return true;
        }
    }
    false
}

fn find_matching_open_loop<'a>(
    loops: &'a [ContinuityMemory],
    resolved_hint: &str,
) -> Option<&'a ContinuityMemory> {
    let hint_lower = resolved_hint.trim().to_ascii_lowercase();
    if hint_lower.len() < 3 {
        return None;
    }
    let hint_tokens = significant_tokens(&hint_lower);

    let mut best: Option<(f32, &'a ContinuityMemory)> = None;
    for mem in loops {
        let title_l = mem.title.to_ascii_lowercase();
        let content_l = mem.content.to_ascii_lowercase();
        if title_l == hint_lower || title_l.contains(&hint_lower) || hint_lower.contains(&title_l) {
            return Some(mem);
        }
        let mem_tokens = significant_tokens(&format!("{title_l} {content_l}"));
        let overlap = token_overlap_ratio(&hint_tokens, &mem_tokens);
        if overlap >= 0.50 && best.as_ref().map_or(true, |(b, _)| overlap > *b) {
            best = Some((overlap, mem));
        }
    }
    best.map(|(_, m)| m)
}

fn contains_change_language(lower: &str) -> bool {
    const CUES: &[&str] = &[
        "switched from",
        "switching from",
        "instead of",
        "replacing",
        "replaced",
        "migrated from",
        "migrating from",
        "no longer",
        "moved from",
        "now uses",
        "now using",
        "deprecated",
    ];
    CUES.iter().any(|c| lower.contains(c))
}

fn significant_tokens(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric() && c != '-' && c != '#')
        .map(|w| w.trim().to_ascii_lowercase())
        .filter(|w| w.len() >= 3 && !is_stopword(w))
        .collect()
}

fn token_overlap_ratio(a: &HashSet<String>, b: &HashSet<String>) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f32;
    let min_len = a.len().min(b.len()) as f32;
    inter / min_len
}

fn jaccard_sets(a: &HashSet<String>, b: &HashSet<String>) -> f32 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let inter = a.intersection(b).count() as f32;
    let union = a.union(b).count() as f32;
    if union == 0.0 {
        0.0
    } else {
        inter / union
    }
}

fn is_stopword(w: &str) -> bool {
    matches!(
        w,
        "the"
            | "and"
            | "for"
            | "that"
            | "this"
            | "with"
            | "from"
            | "are"
            | "was"
            | "were"
            | "have"
            | "has"
            | "had"
            | "will"
            | "use"
            | "using"
            | "decided"
            | "decision"
            | "prefer"
            | "waiting"
            | "blocked"
            | "need"
            | "follow"
            | "about"
            | "into"
    )
}
