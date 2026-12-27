use super::{emit_ui_refresh, opt_bool, opt_str, opt_usize, spec, truncate_str};
use crate::harness::HarnessCustomToolSpec;
use crate::state::{AgentRuntime, AppToolCallContext};
use crate::workforce::resolve_for_agent;
use anyhow::{anyhow, Result};
use jarvis_core::{ContextZone, MemoryCategory, MemoryVisibility, UpsertContinuityMemory};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

pub(crate) fn specs() -> Vec<HarnessCustomToolSpec> {
    vec![
        spec(
            "jarvis_memory_search",
            "Search Memory & Knowledge Base",
            "Fast unified recall across both atomic SQLite memories (user preferences, facts, conventions, and Layer-3 specialist state `agent:<id>`) AND the Personal Knowledge Base (LLM Wiki pages including `wiki/playbooks/` & raw sources). Call this before answering questions about the user's preferences, projects, people, or past decisions.",
            json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Search keywords or phrase. Omit or leave empty to list recent atomic memories."
                    },
                    "scope": {
                        "type": "string",
                        "description": "Optional memory scope filter (e.g. 'global', 'jarvis', 'agent:<id>', or a specific agent ID)."
                    },
                    "include_kb": {
                        "type": "boolean",
                        "description": "Also search Personal Knowledge Base wiki/raw pages (default true)."
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Max results per source (default 12, max 50)."
                    }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_memory_save",
            "Save Atomic Memory",
            "Persist a concise, durable user preference, personal fact, convention, or specialist operational cursor in SQLite memory (global/user facts are automatically mirrored into `wiki/preferences/remembered-facts.md` and `index.md`). Specialists default to their own `agent:<id>` scope. Use clean namespaced keys and update existing keys instead of duplicating. Never store secrets or one-off noise.",
            json!({
                "type": "object",
                "required": ["key", "value"],
                "properties": {
                    "key": { "type": "string", "description": "Stable concise key (e.g. 'pref.code_style', 'user.timezone')." },
                    "value": { "type": "string", "description": "Concise, self-contained factual statement." },
                    "scope": {
                        "type": "string",
                        "description": "Memory scope (default 'global' for Jarvis, or 'agent:<id>' for specialists)."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_memory_delete",
            "Delete Atomic Memory",
            "Delete an obsolete or retracted atomic memory by `id` or by `key` (+ optional `scope`, default 'global' for Jarvis or 'agent:<id>' for specialists).",
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Memory record UUID." },
                    "key": { "type": "string", "description": "Memory key to delete when id is not provided." },
                    "scope": { "type": "string", "description": "Memory scope when deleting by key." }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_kb_overview",
            "Knowledge Base Overview",
            "Inspect the Personal Knowledge Base (LLM Wiki) catalog, graph statistics (wiki/raw counts, playbooks count, links, orphans, broken links), `index.md`, and optionally filter by `category` (including Layer-3 `playbooks`) or include recent `log.md` entries / `SCHEMA.md`.",
            json!({
                "type": "object",
                "properties": {
                    "category": {
                        "type": "string",
                        "description": "Optional category filter (e.g. 'playbooks', 'projects', 'preferences', 'concepts', 'entities', 'syntheses')."
                    },
                    "include_index": { "type": "boolean", "description": "Include index.md contents (default true)." },
                    "include_log_tail": { "type": "boolean", "description": "Include recent log.md entries (default false)." },
                    "include_schema": { "type": "boolean", "description": "Include SCHEMA.md conventions (default false)." }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_kb_read",
            "Read Knowledge Base Page",
            "Read a Markdown page from the Personal Knowledge Base (e.g. `wiki/projects/jarvis.md`, `wiki/preferences/work-style.md`, `wiki/playbooks/<agent_id>.md`, `raw/...`, `index.md`, `SCHEMA.md`) along with its metadata, outbound `[[wikilinks]]`, and backlinks.",
            json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "description": "Relative path inside the Knowledge Base." }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_kb_write",
            "Write Knowledge Base Wiki Page",
            "Create or update a structured Markdown wiki page under `wiki/` (shared categories: `wiki/projects/`, `wiki/entities/`, `wiki/concepts/`, `wiki/syntheses/`, top-level `wiki/`, plus Layer-3 specialist playbooks `wiki/playbooks/<agent_id>.md`; personal `wiki/preferences/` is writable only by Jarvis). Automatically validates `raw/` immutability, rebuilds `index.md`, appends to `log.md`, and reports any broken `[[wikilinks]]`. Always include YAML frontmatter (`title`, `summary`, `tags`, `updated`) and cross-link related pages with `[[wikilinks]]`.",
            json!({
                "type": "object",
                "required": ["path", "content"],
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Relative wiki path (e.g. 'wiki/concepts/techradar.md', 'wiki/projects/jarvis.md', or 'wiki/playbooks/<agent_id>.md')."
                    },
                    "content": {
                        "type": "string",
                        "description": "Full Markdown content starting with YAML frontmatter (`title`, `summary`, `tags`, `updated`)."
                    },
                    "log_note": {
                        "type": "string",
                        "description": "Short reason for this creation/update recorded in log.md."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_kb_ingest",
            "Ingest Raw Source into Knowledge Base",
            "Save a long-form user note, article, meeting transcript, or spec as an immutable raw source under `raw/YYYY-MM-DD-slug.md` (rebuilds `index.md` and logs to `log.md`). After ingesting, compile the key takeaways into interlinked `wiki/` pages with `jarvis_kb_write`.",
            json!({
                "type": "object",
                "required": ["title", "content"],
                "properties": {
                    "title": { "type": "string", "description": "Clear title for the raw source." },
                    "content": { "type": "string", "description": "Verbatim source text/notes to preserve." },
                    "source": { "type": "string", "description": "Optional URL, filename, or origin label." }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_kb_lint",
            "Lint Knowledge Base Health",
            "Run a structural health audit on the Personal Knowledge Base (including Layer-3 `wiki/playbooks/`) to detect broken `[[wikilinks]]`, orphan pages, stub pages, and uncompiled `raw/` sources.",
            json!({ "type": "object", "properties": {} }),
            true,
            true,
        ),
        spec(
            "jarvis_kb_delete",
            "Soft-Delete Knowledge Base Page",
            "Move an obsolete Knowledge Base page into `.trash/` (recoverable via `jarvis_kb_restore`), rebuild `index.md`, and log the removal. Protects `SCHEMA.md`, `index.md`, and `log.md`; specialists can soft-delete shared `wiki/` pages and their own playbook, while personal `wiki/preferences/` and `raw/` remain protected.",
            json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "description": "Relative path of the page to move to trash." }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_kb_restore",
            "List or Restore Deleted Knowledge Base Pages",
            "Inspect soft-deleted Knowledge Base pages in `.trash/` (when called with no arguments) or restore a deleted page back to its original path by `trash_id` or `path`, rebuilding `index.md` and logging the restore.",
            json!({
                "type": "object",
                "properties": {
                    "trash_id": { "type": "string", "description": "Exact trash entry ID returned by `jarvis_kb_delete` or trash listing." },
                    "path": { "type": "string", "description": "Original relative page path to restore its most recently deleted copy." },
                    "overwrite": { "type": "boolean", "description": "Overwrite an existing live page at the original path (default false)." }
                }
            }),
            true,
            false,
        ),
    ]
}

fn default_write_scope_for_ctx(rt: &AgentRuntime, ctx: &AppToolCallContext) -> String {
    if ctx.agent_id == "jarvis" {
        return "global".to_string();
    }
    if let Ok(agent) = rt.get_agent(&ctx.agent_id) {
        if let Some(ws) = agent
            .meta
            .memory_scope
            .as_ref()
            .and_then(|m| m.write_scope.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return ws.to_string();
        }
    }
    format!("agent:{}", ctx.agent_id)
}

pub(crate) fn tool_memory_search(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let query = opt_str(args, "query").unwrap_or("");
    let scope = opt_str(args, "scope");
    let include_kb = opt_bool(args, "include_kb").unwrap_or(true);
    let limit = opt_usize(args, "limit").unwrap_or(12).clamp(1, 50);

    let memories = rt.db.search_memories(query, scope, limit)?;
    let kb_hits = if include_kb && !query.is_empty() {
        rt.kb.search(query, limit).unwrap_or_default()
    } else {
        Vec::new()
    };

    let total = memories.len() + kb_hits.len();
    Ok(json!({
        "query": query,
        "count": total,
        "memories": memories,
        "kb_hits": kb_hits,
        "summary": format!("Found {} memory + {} wiki match(es)", memories.len(), kb_hits.len()),
    }))
}

fn infer_continuity_category_from_key(key: &str) -> (MemoryCategory, &'static str) {
    let lower = key.trim().to_ascii_lowercase();
    if lower.starts_with("user.") {
        (MemoryCategory::Identity, "profile")
    } else if lower.starts_with("pref.") {
        (MemoryCategory::Identity, "preference")
    } else if lower.starts_with("workflow.") {
        (MemoryCategory::Procedural, "workflow")
    } else if lower.starts_with("goal.") {
        (MemoryCategory::Goal, "goal")
    } else {
        (MemoryCategory::Semantic, "fact")
    }
}

pub(crate) async fn tool_memory_save(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let key = opt_str(args, "key").ok_or_else(|| anyhow!("`key` is required"))?;
    let value = opt_str(args, "value").ok_or_else(|| anyhow!("`value` is required"))?;
    let default_scope = default_write_scope_for_ctx(rt, ctx);
    let scope = opt_str(args, "scope").unwrap_or(&default_scope);
    if let Some(scope_guard) = resolve_specialist_memory_scope(rt, ctx) {
        if !scope_guard.can_write_kv_scope(scope) {
            return Err(anyhow!(
                "memory_scope_violation: specialist `{}` cannot modify personal memory in scope `{scope}`",
                ctx.agent_id
            ));
        }
    }

    let clean_key = crate::continuity::collector::sanitize_text(key);
    let clean_key = clean_key.trim();
    if clean_key.is_empty() {
        return Err(anyhow!("`key` is required"));
    }
    let clean_value = crate::continuity::collector::sanitize_text(value);

    let record = rt.db.upsert_memory_record(scope, clean_key, &clean_value)?;
    // Mirror global/user/workspace memories into Layer 2 remembered-facts; keep specialist
    // Layer-3 operational keys (`agent:<id>`) isolated in SQLite without polluting user prefs.
    let mirrored = if scope.starts_with("agent:") || scope.starts_with("mission:") {
        None
    } else {
        let _ = rt.kb.upsert_remembered_fact(scope, clean_key, &clean_value);
        Some("wiki/preferences/remembered-facts.md")
    };

    // Best-effort mirror into Continuity Engine so legacy `jarvis_memory_save` calls feed Continuity.
    let continuity_cfg = rt.continuity_config();
    if continuity_cfg.enabled {
        let (category, subtype) = infer_continuity_category_from_key(clean_key);
        let is_specialist_scoped = scope.starts_with("agent:") || scope.starts_with("mission:");
        let zone = if is_specialist_scoped {
            ContextZone::Global
        } else {
            ContextZone::from_str_loose(&continuity_cfg.default_zone)
        };
        let visibility = if is_specialist_scoped {
            Some(MemoryVisibility::SpecialistOnly)
        } else {
            Some(MemoryVisibility::Orchestrator)
        };
        let _ = rt
            .continuity
            .remember(UpsertContinuityMemory {
                category,
                subtype: subtype.to_string(),
                zone,
                scope: scope.to_string(),
                visibility,
                title: clean_key.to_string(),
                content: clean_value,
                tags: vec![
                    "legacy_memory_save".to_string(),
                    format!("memory_key:{clean_key}"),
                ],
                structured: Some(json!({ "legacy_key": clean_key })),
                pinned: None,
                confidence: Some(0.9),
                salience: None,
                due_at: None,
                source_kind: Some("legacy_memory_save".to_string()),
                source_thread_id: (!ctx.thread_id.trim().is_empty())
                    .then(|| ctx.thread_id.clone()),
                source_run_id: (!ctx.run_id.trim().is_empty()).then(|| ctx.run_id.clone()),
                source_mission_id: None,
                wiki_path: mirrored.map(str::to_string),
                supersedes_id: None,
            })
            .await;
    }

    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.memory_updated",
        json!({ "scope": scope, "key": clean_key }),
    );
    Ok(json!({
        "saved": true,
        "key": record.key,
        "scope": record.scope,
        "record": record,
        "mirrored_to": mirrored,
        "summary": format!("Saved memory `{clean_key}` ({scope})"),
    }))
}

fn resolve_specialist_memory_scope(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
) -> Option<crate::workforce::spec::ResolvedMemoryScope> {
    if ctx.agent_id == "jarvis" {
        return None;
    }
    let agent = rt.get_agent(&ctx.agent_id).ok()?;
    let guardrails = rt.guardrails_config();
    let spec = resolve_for_agent(
        &agent,
        None,
        None,
        &[],
        &[],
        PathBuf::from(rt.current_default_working_directory()),
        &guardrails.default_mission_budget,
        rt.memory_config().proactive_wiki_recall,
        false,
    );
    Some(spec.memory_scope)
}

pub(crate) fn tool_memory_delete(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let specialist_scope = resolve_specialist_memory_scope(rt, ctx);
    let (legacy_deleted, target_scope_key) = if let Some(id) = opt_str(args, "id") {
        let meta = rt.db.get_legacy_memory_scope_key(id).ok().flatten();
        if let (Some(ref scope_guard), Some((ref record_scope, _))) = (&specialist_scope, &meta) {
            if !scope_guard.can_write_kv_scope(record_scope) {
                return Err(anyhow!(
                    "memory_scope_violation: specialist `{}` cannot delete personal memory `{id}` in scope `{record_scope}`",
                    ctx.agent_id
                ));
            }
        }
        let del = rt.db.delete_memory(id)?;
        (del, meta)
    } else if let Some(key) = opt_str(args, "key") {
        let default_scope = default_write_scope_for_ctx(rt, ctx);
        let scope = opt_str(args, "scope").unwrap_or(&default_scope);
        if let Some(ref scope_guard) = specialist_scope {
            if !scope_guard.can_write_kv_scope(scope) {
                return Err(anyhow!(
                    "memory_scope_violation: specialist `{}` cannot delete personal memory in scope `{scope}`",
                    ctx.agent_id
                ));
            }
        }
        let del = rt.db.delete_memory_by_key(scope, key)?;
        (del, Some((scope.to_string(), key.to_string())))
    } else {
        return Err(anyhow!("provide either `id` or `key` to delete a memory"));
    };

    let mut continuity_deleted = 0usize;
    if let Some((ref scope, ref key)) = target_scope_key {
        if let Ok(ids) = rt
            .db
            .find_active_continuity_memory_ids_for_key(Some(scope), key)
        {
            for cid in ids {
                let existing = rt.db.get_continuity_memory(&cid).ok().flatten();
                if rt.db.delete_continuity_memory(&cid).unwrap_or(false) {
                    continuity_deleted += 1;
                    let broad = existing.as_ref().is_some_and(|m| {
                        m.category == MemoryCategory::Identity || m.zone == ContextZone::Global
                    });
                    if broad {
                        let _ = rt.db.mark_snapshots_stale(None, None);
                    } else {
                        let _ = rt
                            .db
                            .mark_snapshots_stale(existing.as_ref().map(|m| m.zone), None);
                    }
                }
            }
        }
    }

    let deleted = legacy_deleted || continuity_deleted > 0;

    if deleted {
        emit_ui_refresh(
            rt,
            ctx,
            "control_plane.memory_updated",
            json!({ "deleted": true }),
        );
    }

    Ok(json!({
        "deleted": deleted,
        "continuity_deleted": continuity_deleted,
        "summary": if deleted { "Deleted memory entry" } else { "Memory entry not found" },
    }))
}

pub(crate) fn tool_kb_overview(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let category_filter = opt_str(args, "category").map(|c| c.to_ascii_lowercase());
    let include_index = opt_bool(args, "include_index").unwrap_or(true);
    let include_log_tail = opt_bool(args, "include_log_tail").unwrap_or(false);
    let include_schema = opt_bool(args, "include_schema").unwrap_or(false);

    let ov = rt.kb.overview()?;
    let playbooks_count = ov
        .wiki_pages
        .iter()
        .filter(|p| p.category.eq_ignore_ascii_case("playbooks"))
        .count();

    let wiki_pages: Vec<Value> = ov
        .wiki_pages
        .iter()
        .filter(|p| {
            category_filter
                .as_deref()
                .map(|cat| p.category.eq_ignore_ascii_case(cat))
                .unwrap_or(true)
        })
        .map(|p| {
            json!({
                "path": p.path,
                "slug": p.slug,
                "title": p.title,
                "category": p.category,
                "summary": p.summary,
                "tags": p.tags,
                "backlink_count": p.backlink_count,
                "word_count": p.word_count,
                "updated_at": p.updated_at,
            })
        })
        .collect();
    let raw_sources: Vec<Value> = ov
        .raw_sources
        .iter()
        .map(|p| {
            json!({
                "path": p.path,
                "title": p.title,
                "source": p.source,
                "word_count": p.word_count,
                "updated_at": p.updated_at,
            })
        })
        .collect();

    let mut resp = json!({
        "root_dir": ov.root_dir,
        "stats": ov.stats,
        "playbooks_count": playbooks_count,
        "category_filter": category_filter,
        "wiki_pages": wiki_pages,
        "raw_sources": raw_sources,
        "summary": format!(
            "{} wiki pages ({} playbooks), {} raw sources, {} links ({} broken)",
            ov.stats.wiki_count,
            playbooks_count,
            ov.stats.raw_count,
            ov.stats.link_count,
            ov.stats.broken_link_count
        ),
    });

    if include_index {
        resp["index_md"] = json!(truncate_str(&ov.index_md, 6000));
    }
    if include_log_tail {
        let tail: String = ov
            .log_md
            .lines()
            .rev()
            .take(50)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        resp["log_tail"] = json!(tail);
    }
    if include_schema {
        resp["schema_md"] = json!(ov.schema_md);
    }
    Ok(resp)
}

pub(crate) fn tool_kb_read(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let path = opt_str(args, "path").ok_or_else(|| anyhow!("`path` is required"))?;
    let page = rt.kb.read_page(path)?;
    Ok(json!({
        "page": page,
        "summary": format!("Read `{}` ({} words)", page.path, page.word_count),
    }))
}

pub(crate) fn tool_kb_write(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let path = opt_str(args, "path").ok_or_else(|| anyhow!("`path` is required"))?;
    let content = args
        .get("content")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow!("`content` is required"))?;
    let log_note = opt_str(args, "log_note");

    // Defense-in-depth Layer-2/Layer-3 wiki write scope enforcement for specialists
    // (mirrors PolicyEngine Stage 1 when tools are executed directly or via tests).
    if let Some(scope_guard) = resolve_specialist_memory_scope(rt, ctx) {
        if !scope_guard.can_write_wiki_path(path) {
            return Err(anyhow!(
                "memory_scope_violation: specialist `{}` cannot modify protected Knowledge Base page `{path}` (personal `wiki/preferences/`, `SCHEMA.md`, `raw/`, and other agents' playbooks are read-only for specialists)",
                ctx.agent_id
            ));
        }
    }

    let page = rt.kb.write_wiki_page(path, content, log_note)?;
    let broken_targets: Vec<&str> = page
        .outbound_links
        .iter()
        .filter(|l| !l.exists)
        .map(|l| l.raw_target.as_str())
        .collect();

    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.kb_updated",
        json!({ "path": page.path, "title": page.title, "category": page.category }),
    );

    Ok(json!({
        "saved": true,
        "path": page.path,
        "slug": page.slug,
        "title": page.title,
        "category": page.category,
        "word_count": page.word_count,
        "outbound_links_count": page.outbound_links.len(),
        "broken_outbound_links": broken_targets,
        "backlinks": page.backlinks,
        "summary": format!("Saved KB page `{}` ({} words)", page.path, page.word_count),
    }))
}

pub(crate) fn tool_kb_ingest(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let title = opt_str(args, "title").ok_or_else(|| anyhow!("`title` is required"))?;
    let content = args
        .get("content")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow!("`content` is required"))?;
    let source = opt_str(args, "source");

    let page = rt.kb.ingest_raw_source(title, source, content)?;
    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.kb_updated",
        json!({ "path": page.path, "title": page.title, "layer": "raw" }),
    );
    Ok(json!({
        "ingested": true,
        "path": page.path,
        "title": page.title,
        "word_count": page.word_count,
        "summary": format!("Ingested raw source `{}`", page.path),
    }))
}

pub(crate) fn tool_kb_lint(rt: &Arc<AgentRuntime>) -> Result<Value> {
    let report = rt.kb.lint()?;
    Ok(json!({
        "report": report,
        "summary": if report.healthy {
            format!("KB healthy ({} wiki pages)", report.total_wiki_pages)
        } else {
            format!(
                "KB lint: {} broken link(s), {} orphan(s), {} uncompiled raw source(s)",
                report.broken_links.len(),
                report.orphan_pages.len(),
                report.uncompiled_raw_sources.len()
            )
        },
    }))
}

pub(crate) fn tool_kb_delete(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let path = opt_str(args, "path").ok_or_else(|| anyhow!("`path` is required"))?;
    if let Some(scope_guard) = resolve_specialist_memory_scope(rt, ctx) {
        if !scope_guard.can_delete_wiki_path(path) {
            return Err(anyhow!(
                "memory_scope_violation: specialist `{}` cannot delete protected Knowledge Base page `{path}`",
                ctx.agent_id
            ));
        }
    }
    let entry = rt
        .kb
        .delete_page(path)?
        .ok_or_else(|| anyhow!("knowledge base page `{path}` not found"))?;
    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.kb_updated",
        json!({ "deleted": entry.original_path, "trash_id": entry.trash_id }),
    );
    Ok(json!({
        "deleted": true,
        "recoverable": true,
        "path": entry.original_path,
        "trash_id": entry.trash_id,
        "entry": entry,
        "summary": format!(
            "Moved KB page `{}` to trash (`{}`); recoverable via `jarvis_kb_restore`",
            entry.original_path, entry.trash_id
        ),
    }))
}

pub(crate) fn tool_kb_restore(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let target = opt_str(args, "trash_id").or_else(|| opt_str(args, "path"));
    let Some(target) = target else {
        let entries = rt.kb.list_deleted_pages()?;
        return Ok(json!({
            "count": entries.len(),
            "entries": entries,
            "summary": format!("{} recoverable deleted KB page(s) in trash", entries.len()),
        }));
    };

    let overwrite = opt_bool(args, "overwrite").unwrap_or(false);
    if let Some(scope_guard) = resolve_specialist_memory_scope(rt, ctx) {
        if let Some(entry) = rt.kb.find_deleted_page(target)? {
            if !scope_guard.can_write_wiki_path(&entry.original_path) {
                return Err(anyhow!(
                    "memory_scope_violation: specialist `{}` cannot restore protected Knowledge Base page `{}`",
                    ctx.agent_id,
                    entry.original_path
                ));
            }
        }
    }

    let page = rt.kb.restore_page(target, overwrite)?;
    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.kb_updated",
        json!({ "restored": page.path, "title": page.title }),
    );
    Ok(json!({
        "restored": true,
        "path": page.path,
        "title": page.title,
        "page": page,
        "summary": format!("Restored KB page `{}`", page.path),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::EventBus;
    use crate::db::Database;
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use crate::mcp_store::McpStore;
    use crate::wiki::KnowledgeBase;
    use async_trait::async_trait;
    use jarvis_core::{
        ContinuityQuery, HarnessCapabilities, HarnessToolSummary, JarvisConfig, MemoryStatus,
    };
    use std::fs;
    use tokio::sync::mpsc;
    use uuid::Uuid;

    struct NoopHarness;

    #[async_trait]
    impl AgentHarness for NoopHarness {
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
        async fn list_builtin_tools(&self) -> Result<Vec<HarnessToolSummary>> {
            Ok(Vec::new())
        }
        async fn send_turn(
            &self,
            req: HarnessTurnRequest,
            _tx: mpsc::UnboundedSender<HarnessEvent>,
        ) -> Result<HarnessTurnResult> {
            Ok(HarnessTurnResult {
                session_id: req.session_id,
                content: String::new(),
                reasoning_text: None,
                already_committed: false,
                tool_executions: Vec::new(),
            })
        }
        async fn respond_permission(
            &self,
            _: &str,
            _: bool,
            _: &str,
            _: Option<String>,
        ) -> Result<()> {
            Ok(())
        }
        async fn configure_session(
            &self,
            _: &str,
            _: Option<&str>,
            _: Option<&str>,
        ) -> Result<()> {
            Ok(())
        }
        async fn respond_user_input(
            &self,
            _: &str,
            _: String,
            _: bool,
            _: bool,
        ) -> Result<()> {
            Ok(())
        }
        async fn respond_tool_invocation(
            &self,
            _: &str,
            _: bool,
            _: String,
            _: Option<String>,
        ) -> Result<()> {
            Ok(())
        }
        async fn cancel_session(&self, _: &str, _: Option<&str>) -> Result<()> {
            Ok(())
        }
        async fn delete_session(&self, _: &str) -> Result<()> {
            Ok(())
        }
    }

    fn make_test_runtime() -> (PathBuf, Arc<AgentRuntime>) {
        let dir = std::env::temp_dir().join(format!("jarvis-mem-kb-f56-{}", Uuid::new_v4()));
        fs::create_dir_all(dir.join("agents")).expect("create agents dir");
        let mut cfg = JarvisConfig::default();
        cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
        cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
        cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
        cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();
        cfg.memory.continuity.enabled = true;
        cfg.memory.continuity.llm_extraction_enabled = false;

        let db = Arc::new(Database::open(&dir.join("jarvis.db")).expect("open db"));
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 3));
        let mcp_store =
            Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).expect("mcp store"));
        let kb = Arc::new(KnowledgeBase::open(dir.join("knowledge")).expect("open kb"));
        let rt = Arc::new(AgentRuntime::new(
            cfg,
            db,
            bus,
            Arc::new(NoopHarness),
            mcp_store,
            kb,
            Vec::new(),
        ));
        (dir, rt)
    }

    #[tokio::test]
    async fn tool_memory_save_update_supersedes_and_delete_forgets_continuity_f5_6() {
        let (dir, rt) = make_test_runtime();
        let ctx = AppToolCallContext {
            agent_id: "jarvis".to_string(),
            thread_id: "t-mem".to_string(),
            run_id: "r-mem".to_string(),
            mission_id: None,
            correlation: jarvis_core::CorrelationContext::root(),
        };

        // 1. Save "UTC"
        let _ = tool_memory_save(
            &rt,
            &ctx,
            &json!({ "key": "user.timezone", "value": "UTC" }),
        )
        .await
        .expect("save UTC");

        // 2. Update same key to "PST"
        let _ = tool_memory_save(
            &rt,
            &ctx,
            &json!({ "key": "user.timezone", "value": "PST" }),
        )
        .await
        .expect("update PST");

        // Verify only "PST" is active and "UTC" is superseded
        let active = rt
            .continuity
            .list_memories(&ContinuityQuery {
                statuses: vec![MemoryStatus::Active],
                ..Default::default()
            })
            .await
            .expect("list active");
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].title, "user.timezone");
        assert_eq!(active[0].content, "PST");
        assert!(active[0]
            .tags
            .iter()
            .any(|t| t == "memory_key:user.timezone"));

        let superseded = rt
            .continuity
            .list_memories(&ContinuityQuery {
                statuses: vec![MemoryStatus::Superseded],
                ..Default::default()
            })
            .await
            .expect("list superseded");
        assert_eq!(superseded.len(), 1);
        assert_eq!(superseded[0].content, "UTC");
        assert_eq!(
            superseded[0].superseded_by_id.as_deref(),
            Some(active[0].id.as_str())
        );

        // 3. Delete by key -> active Continuity memory is forgotten and absent from recall
        let del_res = tool_memory_delete(&rt, &ctx, &json!({ "key": "user.timezone" }))
            .expect("delete memory");
        assert_eq!(del_res["deleted"], json!(true));

        let recalled = rt
            .continuity
            .recall(&ContinuityQuery {
                query: Some("user.timezone PST UTC".to_string()),
                statuses: vec![MemoryStatus::Active],
                limit: 10,
                ..Default::default()
            })
            .await
            .expect("recall after delete");
        assert!(
            recalled.is_empty(),
            "deleted memory must be absent from active Continuity recall, got: {:?}",
            recalled
        );

        drop(rt);
        let _ = fs::remove_dir_all(&dir);
    }
}

