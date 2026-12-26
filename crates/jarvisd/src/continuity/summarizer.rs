use crate::continuity::collector::slugify_scope;
use crate::continuity::temporal::format_deadline_label;
use crate::db::Database;
use crate::providers::{ChatMessage, ProviderRegistry};
use crate::wiki::KnowledgeBase;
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

/// Refresh materialized rolling continuity snapshots (`identity:core`, `work:active_state:<zone>`,
/// and `project:<slug>`) in SQLite. Returns the number of snapshots written/refreshed.
pub async fn refresh_snapshots(
    db: &Arc<Database>,
    providers: Option<&ProviderRegistry>,
    cfg: &ContinuityConfig,
) -> Result<usize> {
    let now = Utc::now();
    let mut refreshed = 0usize;

    // 1. `identity:core` (active Identity + pinned Procedural memories across zones)
    let (identity_mems, procedural_mems) = db
        .read_blocking(|db| {
            let identity_mems = db.list_continuity_memories(&ContinuityQuery {
                categories: vec![MemoryCategory::Identity],
                statuses: vec![MemoryStatus::Active],
                limit: 30,
                ..Default::default()
            })?;
            let procedural_mems = db.list_continuity_memories(&ContinuityQuery {
                categories: vec![MemoryCategory::Procedural],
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

    if !identity_mems.is_empty() || !pinned_procedural.is_empty() {
        let mut draft = String::new();
        if !identity_mems.is_empty() {
            draft.push_str("**Identity & Preferences**\n");
            for m in identity_mems.iter().take(12) {
                draft.push_str(&format!("- {}: {}\n", m.title, compact_one_line(&m.content, 160)));
            }
        }
        if !pinned_procedural.is_empty() {
            if !draft.is_empty() {
                draft.push('\n');
            }
            draft.push_str("**Standing Rules & Conventions**\n");
            for m in pinned_procedural.iter().take(8) {
                draft.push_str(&format!("- {}: {}\n", m.title, compact_one_line(&m.content, 160)));
            }
        }
        let polished = maybe_polish_snapshot(&draft, "identity:core", providers, cfg).await;
        if upsert_if_needed(
            db,
            "identity:core",
            ContextZone::Global,
            "global",
            &polished,
            Some(now),
        )? {
            refreshed += 1;
        }
    }

    // 2. `work:active_state:<zone>` for each zone with active items
    for zone in [
        ContextZone::Global,
        ContextZone::Enterprise,
        ContextZone::Personal,
    ] {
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
                draft.push_str(&format!("- {}: {}\n", m.title, compact_one_line(&m.content, 140)));
            }
        }
        if !facts.is_empty() {
            if !draft.is_empty() {
                draft.push('\n');
            }
            draft.push_str("**Key Context**\n");
            for m in facts.iter().take(5) {
                draft.push_str(&format!("- {}: {}\n", m.title, compact_one_line(&m.content, 140)));
            }
        }

        let key = format!("work:active_state:{}", zone.as_str());
        let polished = maybe_polish_snapshot(&draft, &key, providers, cfg).await;
        if upsert_if_needed(db, &key, zone, "global", &polished, Some(now))? {
            refreshed += 1;
        }
    }

    // 3. `project:<slug>` snapshots for active project scopes (up to 10 most recent)
    let all_active = db
        .read_blocking(|db| {
            db.list_continuity_memories(&ContinuityQuery {
                statuses: vec![MemoryStatus::Active],
                limit: 200,
                ..Default::default()
            })
        })
        .await?;
    let mut by_project: BTreeMap<String, Vec<ContinuityMemory>> = BTreeMap::new();
    for m in all_active {
        if m.scope.starts_with("project:") {
            by_project.entry(m.scope.clone()).or_default().push(m);
        }
    }

    for (scope, mems) in by_project.into_iter().take(10) {
        let slug = scope
            .strip_prefix("project:")
            .map(slugify_scope)
            .unwrap_or_default();
        if slug.is_empty() || mems.is_empty() {
            continue;
        }
        let primary_zone = mems[0].zone;
        let mut draft = format!("**Project `{slug}` Continuity**\n");
        for m in mems.iter().take(10) {
            draft.push_str(&format!(
                "- [{}] {}: {}\n",
                m.category.as_str(),
                m.title,
                compact_one_line(&m.content, 150)
            ));
        }
        let key = format!("project:{slug}");
        let polished = maybe_polish_snapshot(&draft, &key, providers, cfg).await;
        if upsert_if_needed(db, &key, primary_zone, &scope, &polished, Some(now))? {
            refreshed += 1;
        }
    }

    Ok(refreshed)
}

/// Project high-salience confirmed decisions, project summaries, and active continuity syntheses
/// into the compiled Personal Knowledge Base (`wiki/syntheses/continuity-brief.md` and
/// `wiki/projects/<slug>-continuity.md`) with YAML frontmatter + `[[wikilinks]]`, updating
/// `wiki_path` on synced records without duplicating content.
pub fn sync_to_wiki(
    db: &Database,
    kb: &KnowledgeBase,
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
        if write_wiki_if_changed(kb, &rel_path, &md, &format!("continuity sync for project {slug}"))? {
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
    if write_wiki_if_changed(kb, brief_path, &brief_md, "continuity synthesis sync")? {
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
        if !existing.stale && existing.content_md.trim() == trimmed {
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
    providers: Option<&ProviderRegistry>,
    cfg: &ContinuityConfig,
) -> String {
    if !cfg.llm_extraction_enabled || draft.chars().count() < 600 {
        return draft.trim().to_string();
    }
    let Some(registry) = providers else {
        return draft.trim().to_string();
    };
    let Some((provider, model_override)) = registry.resolve_fast_utility() else {
        return draft.trim().to_string();
    };

    let messages = vec![
        ChatMessage {
            role: "system".to_string(),
            content: "Tighten this continuity markdown snapshot into crisp, high-signal bullets under 250 words. Preserve every concrete decision, ticket ID, deadline, and preference. Output markdown only.".to_string(),
            images: Vec::new(),
            tool_call_id: None,
            name: None,
        },
        ChatMessage {
            role: "user".to_string(),
            content: format!("Snapshot `{snapshot_key}`:\n\n{draft}"),
            images: Vec::new(),
            tool_call_id: None,
            name: None,
        },
    ];

    let res = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        provider.complete(model_override.as_deref(), &messages, &[]),
    )
    .await;

    match res {
        Ok(Ok(resp)) => resp
            .content
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
            .unwrap_or_else(|| draft.trim().to_string()),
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

    if let Some(id_snap) = snapshots.iter().find(|s| s.snapshot_key == "identity:core") {
        out.push_str("## Identity & Standing Preferences\n\n");
        out.push_str(id_snap.content_md.trim());
        out.push_str("\n\n");
    }

    let work_snaps: Vec<&jarvis_core::ContinuitySnapshot> = snapshots
        .iter()
        .filter(|s| s.snapshot_key.starts_with("work:active_state:"))
        .collect();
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
    kb: &KnowledgeBase,
    rel_path: &str,
    new_content: &str,
    log_note: &str,
) -> Result<bool> {
    if let Ok(existing) = kb.read_page(rel_path) {
        if strip_updated_frontmatter(&existing.content) == strip_updated_frontmatter(new_content) {
            return Ok(false);
        }
    }
    kb.write_wiki_page(rel_path, new_content, Some(log_note))?;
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
