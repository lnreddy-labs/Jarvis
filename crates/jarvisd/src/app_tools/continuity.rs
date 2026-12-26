use super::{emit_ui_refresh, opt_bool, opt_str, opt_string_vec, opt_usize, spec};
use crate::db::parse_task_timestamp;
use crate::harness::HarnessCustomToolSpec;
use crate::state::{AgentRuntime, AppToolCallContext};
use anyhow::{anyhow, Result};
use jarvis_core::{
    ContextZone, ContinuityQuery, MemoryCategory, MemoryStatus, UpsertContinuityMemory,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub(crate) fn continuity_specs() -> Vec<HarnessCustomToolSpec> {
    vec![
        spec(
            "jarvis_continuity_recall",
            "Recall Continuity Memories",
            "Query the Continuity Engine for typed long-term memories (identity, episodic decisions, semantic project facts, active goals/open loops, and procedural playbooks) ranked by FTS5 relevance, entity graph overlap, recency, salience, and urgency.",
            json!({
                "type": "object",
                "required": ["query"],
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Search query or topic to recall from Continuity memory."
                    },
                    "categories": {
                        "type": "array",
                        "items": {
                            "type": "string",
                            "enum": ["identity", "episodic", "semantic", "goal", "procedural"]
                        },
                        "description": "Optional list of memory categories to filter by."
                    },
                    "zone": {
                        "type": "string",
                        "enum": ["global", "enterprise", "personal"],
                        "description": "Optional context zone filter (`global`, `enterprise`, or `personal`)."
                    },
                    "scope": {
                        "type": "string",
                        "description": "Optional scope filter (e.g. `global`, `project:jarvis`, `agent:<id>`)."
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum memories to return (default 12, max 50)."
                    }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_continuity_remember",
            "Remember Continuity Memory",
            "Explicitly store a typed Continuity memory (user preference/identity, decision, project fact, open loop/commitment, or procedural rule). Supports optional context zone, scope, tags, pinning, due dates, and superseding an older memory ID.",
            json!({
                "type": "object",
                "required": ["category", "title", "content"],
                "properties": {
                    "category": {
                        "type": "string",
                        "enum": ["identity", "episodic", "semantic", "goal", "procedural"],
                        "description": "Typed memory category."
                    },
                    "subtype": {
                        "type": "string",
                        "description": "Optional subtype (e.g. 'preference', 'decision', 'open_loop', 'waiting_on', 'project_fact', 'playbook')."
                    },
                    "title": {
                        "type": "string",
                        "description": "Short, scannable title for the memory."
                    },
                    "content": {
                        "type": "string",
                        "description": "Concise, self-contained factual statement or commitment."
                    },
                    "zone": {
                        "type": "string",
                        "enum": ["global", "enterprise", "personal"],
                        "description": "Context zone (defaults to configured Continuity default zone)."
                    },
                    "scope": {
                        "type": "string",
                        "description": "Memory scope (default 'global', e.g. 'project:jarvis')."
                    },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional search/grouping tags."
                    },
                    "pinned": {
                        "type": "boolean",
                        "description": "Pin high-priority memory so it never decays."
                    },
                    "due_at": {
                        "type": "string",
                        "description": "Optional due timestamp (RFC-3339 or YYYY-MM-DD) for goals or open loops."
                    },
                    "supersedes_id": {
                        "type": "string",
                        "description": "Optional existing continuity memory ID that this new memory supersedes."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_continuity_close_loop",
            "Close Continuity Open Loop",
            "Mark an active Continuity open loop, goal, or commitment as resolved by its `memory_id`, with an optional `resolution_note`.",
            json!({
                "type": "object",
                "required": ["memory_id"],
                "properties": {
                    "memory_id": {
                        "type": "string",
                        "description": "UUID of the active open loop / goal memory to resolve."
                    },
                    "resolution_note": {
                        "type": "string",
                        "description": "Optional concise note explaining how or when the loop was resolved."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_continuity_state",
            "Get Continuity State Brief",
            "Fetch a structured ContinuityStateBrief summarizing memory counts by category, active work snapshot, identity summary, top active open loops, and recent decisions for an optional `zone` and `scope`.",
            json!({
                "type": "object",
                "properties": {
                    "zone": {
                        "type": "string",
                        "enum": ["global", "enterprise", "personal"],
                        "description": "Optional context zone filter."
                    },
                    "scope": {
                        "type": "string",
                        "description": "Optional scope filter (e.g. 'global', 'project:jarvis')."
                    }
                }
            }),
            true,
            true,
        ),
    ]
}

fn parse_zone_filter(raw: Option<&str>) -> Option<ContextZone> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
        None
    } else {
        Some(ContextZone::from_str_loose(trimmed))
    }
}

pub(crate) async fn tool_continuity_recall(
    rt: &Arc<AgentRuntime>,
    args: &Value,
) -> Result<Value> {
    let query_text = opt_str(args, "query").map(str::to_string);
    let categories: Vec<MemoryCategory> = opt_string_vec(args, "categories")
        .unwrap_or_default()
        .into_iter()
        .map(|c| MemoryCategory::from_str_loose(&c))
        .collect();
    let zones: Vec<ContextZone> = parse_zone_filter(opt_str(args, "zone"))
        .into_iter()
        .collect();
    let scopes: Vec<String> = opt_str(args, "scope")
        .map(|s| vec![s.to_string()])
        .unwrap_or_default();
    let limit = opt_usize(args, "limit").unwrap_or(12).clamp(1, 50);

    let query = ContinuityQuery {
        query: query_text.clone(),
        categories,
        zones,
        scopes,
        statuses: vec![MemoryStatus::Active],
        visibilities: Vec::new(),
        limit,
    };

    let results = rt.continuity.recall(&query).await?;
    Ok(json!({
        "query": query_text.unwrap_or_default(),
        "count": results.len(),
        "memories": results,
        "summary": format!("Recalled {} continuity memory item(s)", results.len()),
    }))
}

pub(crate) async fn tool_continuity_remember(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let title = opt_str(args, "title").ok_or_else(|| anyhow!("`title` is required"))?;
    let content = opt_str(args, "content").ok_or_else(|| anyhow!("`content` is required"))?;
    let category = opt_str(args, "category")
        .map(MemoryCategory::from_str_loose)
        .unwrap_or(MemoryCategory::Semantic);
    let subtype = opt_str(args, "subtype").unwrap_or("").to_string();
    let zone = parse_zone_filter(opt_str(args, "zone")).unwrap_or_else(|| {
        ContextZone::from_str_loose(&rt.continuity_config().default_zone)
    });
    let scope = opt_str(args, "scope").unwrap_or("global").to_string();
    let tags = opt_string_vec(args, "tags").unwrap_or_default();
    let pinned = opt_bool(args, "pinned");
    let due_at = match opt_str(args, "due_at") {
        Some(raw) => Some(parse_task_timestamp(raw)?),
        None => None,
    };
    let supersedes_id = opt_str(args, "supersedes_id").map(str::to_string);

    let source_thread_id = (!ctx.thread_id.trim().is_empty()).then(|| ctx.thread_id.clone());
    let source_run_id = (!ctx.run_id.trim().is_empty()).then(|| ctx.run_id.clone());

    let input = UpsertContinuityMemory {
        category,
        subtype,
        zone,
        scope,
        visibility: None,
        title: title.to_string(),
        content: content.to_string(),
        tags,
        structured: None,
        pinned,
        confidence: Some(0.95),
        salience: None,
        due_at,
        source_kind: Some("tool".to_string()),
        source_thread_id,
        source_run_id,
        source_mission_id: None,
        wiki_path: None,
        supersedes_id,
    };

    let memory = rt.continuity.remember(input).await?;
    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.continuity_updated",
        json!({
            "action": "remember",
            "id": memory.id,
            "category": memory.category,
            "zone": memory.zone,
        }),
    );

    Ok(json!({
        "saved": true,
        "memory": memory,
        "summary": format!(
            "Remembered [{}] `{}` ({}/{})",
            memory.category.as_str(),
            memory.title,
            memory.zone.as_str(),
            memory.scope
        ),
    }))
}

pub(crate) async fn tool_continuity_close_loop(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let memory_id = opt_str(args, "memory_id").ok_or_else(|| anyhow!("`memory_id` is required"))?;
    let resolution_note = opt_str(args, "resolution_note");

    let resolved = rt
        .continuity
        .resolve_open_loop(memory_id, resolution_note)
        .await?
        .ok_or_else(|| anyhow!("continuity open loop `{memory_id}` not found"))?;

    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.continuity_updated",
        json!({
            "action": "resolve_open_loop",
            "id": resolved.id,
            "status": resolved.status,
        }),
    );

    Ok(json!({
        "resolved": true,
        "memory": resolved,
        "summary": format!("Resolved open loop `{}`", resolved.title),
    }))
}

pub(crate) async fn tool_continuity_state(
    rt: &Arc<AgentRuntime>,
    args: &Value,
) -> Result<Value> {
    let zone = parse_zone_filter(opt_str(args, "zone"));
    let scope = opt_str(args, "scope");

    let brief = rt.continuity.get_continuity_brief(zone, scope).await?;
    let summary = format!(
        "Continuity state: {} active open loop(s), {} entities, {} snapshots",
        brief.active_open_loops_count, brief.entities_count, brief.snapshots_count
    );

    let mut value = serde_json::to_value(&brief)?;
    if let Some(obj) = value.as_object_mut() {
        obj.insert("summary".to_string(), json!(summary));
    }
    Ok(value)
}
