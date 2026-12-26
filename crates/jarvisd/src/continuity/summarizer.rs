use crate::continuity::collector::slugify_scope;
use crate::continuity::ports::{ContinuityLlmPort, ContinuityWikiPort};
use crate::continuity::temporal::format_deadline_label;
use crate::db::Database;
use anyhow::Result;
use chrono::Utc;
use jarvis_core::{
    ContextZone, ContinuityConfig, ContinuityMemory, ContinuityQuery, MemoryCategory, MemoryStatus,
    UpdateContinuityMemoryRequest,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Fast deterministic token estimator (`chars / 4`, rounded up, `0` when empty).
pub fn estimate_tokens(text: &str) -> usize {
    let chars = text.chars().count();
    if chars == 0 {
        0
    } else {
        (chars + 3) / 4
    }
}

const ALL_ZONES: [ContextZone; 3] = [
    ContextZone::Global,
    ContextZone::Enterprise,
    ContextZone::Personal,
];

fn zone_rank(zone: ContextZone) -> u8 {
    match zone {
        ContextZone::Global => 0,
        ContextZone::Enterprise => 1,
        ContextZone::Personal => 2,
    }
}

/// Refresh materialized rolling continuity snapshots (`identity:core:<zone>`,
/// `work:active_state:<zone>`, and `project:<zone>:<slug>`) in SQLite.
/// Deletes legacy unpartitioned or stale empty snapshots.
/// Returns the number of snapshots written/refreshed or cleaned up.
pub async fn refresh_snapshots(
    db: &Arc<Database>,
    llm: Option<&dyn ContinuityLlmPort>,
    cfg: &ContinuityConfig,
) -> Result<usize> {
    let now = Utc::now();
    let mut refreshed = 0usize;

    // Remove legacy cross-zone `identity:core` row if present so Personal memories
    // can never leak into Enterprise sessions through a shared Global snapshot.
    if db.delete_continuity_snapshot("identity:core")? > 0 {
        refreshed += 1;
    }

    // 1. `identity:core:<zone>` (active Identity + pinned/high-salience Procedural memories
    //    strictly partitioned by zone)
    for zone in ALL_ZONES {
        let key = format!("identity:core:{}", zone.as_str());
        let (identity_mems, procedural_mems) = db
            .read_blocking(move |db| {
                let identity_mems = db.list_continuity_memories(&ContinuityQuery {
                    categories: vec![MemoryCategory::Identity],
                    zones: vec![zone],
                    statuses: vec![MemoryStatus::Active],
                    limit: 30,
                    ..Default::default()
                })?;
                let procedural_mems = db.list_continuity_memories(&ContinuityQuery {
                    categories: vec![MemoryCategory::Procedural],
                    zones: vec![zone],
                    statuses: vec![MemoryStatus::Active],
                    limit: 20,
                    ..Default::default()
                })?;
                Ok((identity_mems, procedural_mems))
            })
            .await?;
        let pinned_procedural: Vec<ContinuityMemory> = procedural_mems
            .into_iter()
            .filter(|m| m.pinned || m.salience >= 0.8)
            .take(10)
            .collect();

        if identity_mems.is_empty() && pinned_procedural.is_empty() {
            if db.delete_continuity_snapshot(&key)? > 0 {
                refreshed += 1;
            }
            continue;
        }

        let mut draft = String::new();
        if !identity_mems.is_empty() {
            draft.push_str("**Identity & Preferences**\n");
            for m in identity_mems.iter().take(12) {
                draft.push_str(&format!(
                    "- {}: {}\n",
                    m.title,
                    compact_one_line(&m.content, 160)
                ));
            }
        }
        if !pinned_procedural.is_empty() {
            if !draft.is_empty() {
                draft.push('\n');
            }
            draft.push_str("**Standing Rules & Conventions**\n");
            for m in pinned_procedural.iter().take(8) {
                draft.push_str(&format!(
                    "- {}: {}\n",
                    m.title,
                    compact_one_line(&m.content, 160)
                ));
            }
        }
        let polished = maybe_polish_snapshot(&draft, &key, llm, cfg).await;
        if upsert_if_needed(db, &key, zone, "global", &polished, Some(now))? {
            refreshed += 1;
        }
    }

    // 2. `work:active_state:<zone>` for each zone with active items
    for zone in ALL_ZONES {
        let key = format!("work:active_state:{}", zone.as_str());
        let (loops, decisions, facts) = db
            .read_blocking(move |db| {
                let loops = db.list_active_open_loops(&[zone], 10)?;
                let decisions = db.list_continuity_memories(&ContinuityQuery {
                    categories: vec![MemoryCategory::Episodic],
                    zones: vec![zone],
                    statuses: vec![MemoryStatus::Active],
                    limit: 10,
                    ..Default::default()
                })?;
                let facts = db.list_continuity_memories(&ContinuityQuery {
                    categories: vec![MemoryCategory::Semantic],
                    zones: vec![zone],
                    statuses: vec![MemoryStatus::Active],
                    limit: 10,
                    ..Default::default()
                })?;
                Ok((loops, decisions, facts))
            })
            .await?;

        if loops.is_empty() && decisions.is_empty() && facts.is_empty() {
            if db.delete_continuity_snapshot(&key)? > 0 {
                refreshed += 1;
            }
            continue;
        }

        let mut draft = String::new();
        if !loops.is_empty() {
            draft.push_str("**Active Open Loops**\n");
            for m in loops.iter().take(6) {
                let due_tag = m
                    .due_at
                    .map(|d| format!(" [{}]", format_deadline_label(d, now)))
                    .unwrap_or_default();
                draft.push_str(&format!(
                    "- {}{}: {}\n",
                    m.title,
                    due_tag,
                    compact_one_line(&m.content, 140)
                ));
            }
        }
        if !decisions.is_empty() {
            if !draft.is_empty() {
                draft.push('\n');
            }
            draft.push_str("**Recent Decisions**\n");
            for m in decisions.iter().take(5) {
                draft.push_str(&format!(
                    "- {}: {}\n",
                    m.title,
                    compact_one_line(&m.content, 140)
                ));
            }
        }
        if !facts.is_empty() {
            if !draft.is_empty() {
                draft.push('\n');
            }
            draft.push_str("**Key Context**\n");
            for m in facts.iter().take(5) {
                draft.push_str(&format!(
                    "- {}: {}\n",
                    m.title,
                    compact_one_line(&m.content, 140)
                ));
            }
        }

        let polished = maybe_polish_snapshot(&draft, &key, llm, cfg).await;
        if upsert_if_needed(db, &key, zone, "global", &polished, Some(now))? {
            refreshed += 1;
        }
    }

    // 3. `project:<zone>:<slug>` snapshots strictly partitioned by `(zone, scope)`
    let mut active_project_keys: Vec<String> = Vec::new();
    for zone in ALL_ZONES {
        let zone_active = db
            .read_blocking(move |db| {
                db.list_continuity_memories(&ContinuityQuery {
                    zones: vec![zone],
                    statuses: vec![MemoryStatus::Active],
                    limit: 200,
                    ..Default::default()
                })
            })
            .await?;

        let mut by_slug: BTreeMap<String, (String, Vec<ContinuityMemory>)> = BTreeMap::new();
        for m in zone_active {
            let Some(raw_slug) = m.scope.strip_prefix("project:") else {
                continue;
            };
            let slug = slugify_scope(raw_slug);
            if slug.is_empty() {
                continue;
            }
            let entry = by_slug
                .entry(slug)
                .or_insert_with(|| (m.scope.clone(), Vec::new()));
            entry.1.push(m);
        }

        for (slug, (scope, mems)) in by_slug.into_iter().take(10) {
            if mems.is_empty() {
                continue;
            }
            let mut draft = format!("**Project `{slug}` Continuity**\n");
            for m in mems.iter().take(10) {
                draft.push_str(&format!(
                    "- [{}] {}: {}\n",
                    m.category.as_str(),
                    m.title,
                    compact_one_line(&m.content, 150)
                ));
            }
            let key = format!("project:{}:{}", zone.as_str(), slug);
            let polished = maybe_polish_snapshot(&draft, &key, llm, cfg).await;
            if upsert_if_needed(db, &key, zone, &scope, &polished, Some(now))? {
                refreshed += 1;
            }
            active_project_keys.push(key);
        }
    }

    let deleted_projects = db.delete_stale_project_snapshots(&active_project_keys)?;
    if deleted_projects > 0 {
        refreshed += deleted_projects;
    }

    Ok(refreshed)
}

/// Project high-salience confirmed decisions, project summaries, and active continuity syntheses
/// into the compiled Personal Knowledge Base (`wiki/syntheses/continuity-brief.md` and
/// `wiki/projects/<slug>-continuity.md`) with YAML frontmatter + `[[wikilinks]]`, updating
/// `wiki_path` on synced records without duplicating content.
pub fn sync_to_wiki(
    db: &Database,
    wiki: &dyn ContinuityWikiPort,
    cfg: &ContinuityConfig,
) -> Result<usize> {
    if !cfg.wiki_sync_enabled {
        return Ok(0);
    }

    let high_salience = db.list_high_salience_memories_for_wiki_sync(0.75, 100)?;
    let snapshots = db.list_continuity_snapshots(None)?;
    if high_salience.is_empty() && snapshots.is_empty() {
        return Ok(0);
    }

    let today = Utc::now().format("%Y-%m-%d").to_string();
    let mut pages_written = 0usize;

    // Partition high-salience memories by project scope
    let mut project_groups: BTreeMap<String, Vec<ContinuityMemory>> = BTreeMap::new();
    let mut global_items: Vec<ContinuityMemory> = Vec::new();
    for mem in high_salience {
        if let Some(raw_slug) = mem.scope.strip_prefix("project:") {
            let slug = slugify_scope(raw_slug);
            if !slug.is_empty() {
                project_groups.entry(slug).or_default().push(mem);
                continue;
            }
        }
        global_items.push(mem);
    }

    // 1. Write per-project continuity wiki pages (`wiki/projects/<slug>-continuity.md`)
    let mut synced_project_slugs: BTreeSet<String> = BTreeSet::new();
    for (slug, mems) in &project_groups {
        if mems.is_empty() {
            continue;
        }
        let rel_path = format!("wiki/projects/{slug}-continuity.md");
        let md = render_project_wiki_page(slug, mems, &today);
        if write_wiki_if_changed(
            wiki,
            &rel_path,
            &md,
            &format!("continuity sync for project {slug}"),
        )? {
            pages_written += 1;
        }
        synced_project_slugs.insert(slug.clone());

        for mem in mems {
            if mem.wiki_path.as_deref() != Some(rel_path.as_str()) {
                let _ = db.update_continuity_memory(
                    &mem.id,
                    &UpdateContinuityMemoryRequest {
                        wiki_path: Some(rel_path.clone()),
                        ..Default::default()
                    },
                );
            }
        }
    }

    // 2. Write master continuity synthesis (`wiki/syntheses/continuity-brief.md`)
    let brief_path = "wiki/syntheses/continuity-brief.md";
    let brief_md = render_master_continuity_brief(
        &global_items,
        &snapshots,
        &synced_project_slugs,
        &today,
    );
    if write_wiki_if_changed(wiki, brief_path, &brief_md, "continuity synthesis sync")? {
        pages_written += 1;
    }

    for mem in &global_items {
        if mem.wiki_path.as_deref() != Some(brief_path) {
            let _ = db.update_continuity_memory(
                &mem.id,
                &UpdateContinuityMemoryRequest {
                    wiki_path: Some(brief_path.to_string()),
                    ..Default::default()
                },
            );
        }
    }

    Ok(pages_written)
}

fn upsert_if_needed(
    db: &Database,
    key: &str,
    zone: ContextZone,
    scope: &str,
    content_md: &str,
    cursor_ts: Option<chrono::DateTime<Utc>>,
) -> Result<bool> {
    let trimmed = content_md.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }
    if let Ok(Some(existing)) = db.get_continuity_snapshot(key) {
        if !existing.stale
            && existing.zone == zone
            && existing.scope == scope
            && existing.content_md.trim() == trimmed
        {
            return Ok(false);
        }
    }
    let tokens = estimate_tokens(trimmed);
    db.upsert_continuity_snapshot(key, zone, scope, trimmed, tokens, cursor_ts)?;
    Ok(true)
}

async fn maybe_polish_snapshot(
    draft: &str,
    snapshot_key: &str,
    llm: Option<&dyn ContinuityLlmPort>,
    cfg: &ContinuityConfig,
) -> String {
    if !cfg.llm_extraction_enabled || draft.chars().count() < 600 {
        return draft.trim().to_string();
    }
    let Some(llm_port) = llm else {
        return draft.trim().to_string();
    };
    if !llm_port.is_available() {
        return draft.trim().to_string();
    }

    let system_prompt = "Tighten this continuity markdown snapshot into crisp, high-signal bullets under 250 words. Preserve every concrete decision, ticket ID, deadline, and preference. Output markdown only.";
    let user_prompt = format!("Snapshot `{snapshot_key}`:\n\n{draft}");

    let res = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        llm_port.complete_utility(system_prompt, &user_prompt),
    )
    .await;

    match res {
        Ok(Ok(Some(content))) => {
            let trimmed = content.trim();
            if trimmed.is_empty() {
                draft.trim().to_string()
            } else {
                trimmed.to_string()
            }
        }
        _ => draft.trim().to_string(),
    }
}

fn render_master_continuity_brief(
    global_items: &[ContinuityMemory],
    snapshots: &[jarvis_core::ContinuitySnapshot],
    project_slugs: &BTreeSet<String>,
    today: &str,
) -> String {
    let mut out = format!(
        "---\ntitle: Continuity Brief\nsummary: Living synthesis of confirmed decisions, active open loops, preferences, and project continuity.\ntags: [continuity, synthesis, memory]\nupdated: {today}\n---\n\n# Continuity Brief\n\n_Auto-projected from the Jarvis Continuity Engine. See [[overview]] for Knowledge Base conventions._\n\n"
    );

    let mut id_snaps: Vec<&jarvis_core::ContinuitySnapshot> = snapshots
        .iter()
        .filter(|s| {
            s.snapshot_key
                .strip_prefix("identity:core:")
                .map(|z| z == s.zone.as_str())
                .unwrap_or(false)
        })
        .collect();
    id_snaps.sort_by_key(|s| (zone_rank(s.zone), s.snapshot_key.as_str()));
    if !id_snaps.is_empty() {
        out.push_str("## Identity & Standing Preferences\n\n");
        for snap in id_snaps {
            out.push_str(&format!("### Zone: `{}`\n\n", snap.zone.as_str()));
            out.push_str(snap.content_md.trim());
            out.push_str("\n\n");
        }
    }

    let mut work_snaps: Vec<&jarvis_core::ContinuitySnapshot> = snapshots
        .iter()
        .filter(|s| s.snapshot_key.starts_with("work:active_state:"))
        .collect();
    work_snaps.sort_by_key(|s| (zone_rank(s.zone), s.snapshot_key.as_str()));
    if !work_snaps.is_empty() {
        out.push_str("## Active Work State\n\n");
        for snap in work_snaps {
            out.push_str(&format!("### Zone: `{}`\n\n", snap.zone.as_str()));
            out.push_str(snap.content_md.trim());
            out.push_str("\n\n");
        }
    }

    if !global_items.is_empty() {
        out.push_str("## High-Salience Decisions & Facts\n\n");
        for mem in global_items.iter().take(25) {
            out.push_str(&format!(
                "- **[{} · {}]** {} — {}\n",
                mem.category.as_str(),
                mem.zone.as_str(),
                mem.title,
                compact_one_line(&mem.content, 240)
            ));
        }
        out.push('\n');
    }

    if !project_slugs.is_empty() {
        out.push_str("## Project Continuity Pages\n\n");
        for slug in project_slugs {
            out.push_str(&format!(
                "- [[projects/{slug}-continuity|Project {slug} Continuity]]\n"
            ));
        }
        out.push('\n');
    }

    out
}

fn render_project_wiki_page(
    slug: &str,
    mems: &[ContinuityMemory],
    today: &str,
) -> String {
    let mut out = format!(
        "---\ntitle: \"Project {slug} Continuity\"\nsummary: High-salience decisions, architecture facts, conventions, and open loops for {slug}.\ntags: [continuity, project, {slug}]\nupdated: {today}\n---\n\n# Project `{slug}` Continuity\n\n_Linked from [[syntheses/continuity-brief|Continuity Brief]]._\n\n"
    );

    let sections = [
        ("Decisions", MemoryCategory::Episodic),
        ("Architecture & Knowledge", MemoryCategory::Semantic),
        ("Conventions & Procedures", MemoryCategory::Procedural),
        ("Active Open Loops", MemoryCategory::Goal),
        ("Preferences", MemoryCategory::Identity),
    ];

    for (heading, cat) in sections {
        let items: Vec<&ContinuityMemory> = mems.iter().filter(|m| m.category == cat).collect();
        if items.is_empty() {
            continue;
        }
        out.push_str(&format!("## {heading}\n\n"));
        for mem in items {
            let tag_str = if mem.tags.is_empty() {
                String::new()
            } else {
                format!(" _({})_", mem.tags.join(", "))
            };
            out.push_str(&format!(
                "- **{}**{} — {}\n",
                mem.title,
                tag_str,
                compact_one_line(&mem.content, 280)
            ));
        }
        out.push('\n');
    }

    out
}

fn write_wiki_if_changed(
    wiki: &dyn ContinuityWikiPort,
    rel_path: &str,
    new_content: &str,
    log_note: &str,
) -> Result<bool> {
    if let Ok(Some(existing)) = wiki.read_page_content(rel_path) {
        if strip_updated_frontmatter(&existing) == strip_updated_frontmatter(new_content) {
            return Ok(false);
        }
    }
    wiki.write_page(rel_path, new_content, Some(log_note))?;
    Ok(true)
}

fn strip_updated_frontmatter(md: &str) -> String {
    md.lines()
        .filter(|line| !line.trim_start().starts_with("updated:"))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn compact_one_line(s: &str, max_chars: usize) -> String {
    let single = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if single.chars().count() <= max_chars {
        single
    } else {
        let mut out: String = single.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}
