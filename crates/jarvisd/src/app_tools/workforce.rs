use super::{
    emit_ui_refresh, normalize_agent_mode, normalize_permission_mode, opt_bool, opt_str,
    opt_string_vec, opt_usize, sanitize_agent_id, slugify_automation_id, spec, truncate_str,
};
use crate::harness::HarnessCustomToolSpec;
use crate::scheduler::validate_triggers;
use crate::state::{AgentRuntime, AppToolCallContext};
use crate::workforce::builder::{
    activate_specialist, canonicalize_specialist_id, check_anti_sprawl, draft_specialist,
    record_dry_run_outcome, SprawlCheckOutcome,
};
use crate::workforce::builtin_archetypes;
use anyhow::{anyhow, Result};
use jarvis_core::{
    ActivateSpecialistRequest, AgentDefinition, AgentFrontmatter, AgentPermissions, ArchetypeId,
    AutonomyTier, BusEvent, DraftSpecialistRequest, DryRunReport, EventKind, MemoryScopeConfig,
    RunStatus, SpecialistBudgetDefaults, TriggerSpec,
};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) fn specs() -> Vec<HarnessCustomToolSpec> {
    vec![
        spec(
            "jarvis_list_agents",
            "List Agents & Automations",
            "List all loaded Jarvis agents, persistent specialists, and automations with total/enabled counts, archetype, autonomy_tier, draft status, dry-run status, active_mission_count, schedules/triggers, next_run_at, active_run_id, last_run, run counts, and configured MCP servers.",
            json!({
                "type": "object",
                "properties": {
                    "include_disabled": {
                        "type": "boolean",
                        "description": "Include disabled agents/automations (default true)."
                    }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_get_automation",
            "Inspect Automation / Agent",
            "Get full details of a specific agent or automation, including its full Markdown instructions/runbook, triggers, schedule, MCP servers, settings, and recent run history.",
            json!({
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string", "description": "Agent/automation ID (e.g. 'daily-briefing')." }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_upsert_automation",
            "Create or Update Automation",
            "Create a new Jarvis automation/agent or update an existing one by writing its AGENT.md, validating triggers, enforcing anti-sprawl guardrails (blocks one-time personal reminders — use `jarvis_create_tasks` instead — and rejects duplicate or timestamp-suffixed slugs like `*-20261222`), reloading agents, and reconciling the live background scheduler immediately. Prefer `jarvis_workforce_draft_specialist` -> `jarvis_workforce_dry_run_specialist` -> `jarvis_workforce_activate_specialist` when onboarding new persistent specialists.",
            json!({
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "Lowercase kebab-case ID (e.g. 'morning-pr-digest'). Auto-derived from name when creating; required when updating an existing automation."
                    },
                    "name": {
                        "type": "string",
                        "description": "Human-readable automation title (required when creating)."
                    },
                    "description": {
                        "type": "string",
                        "description": "Concise one-sentence summary of what the automation does."
                    },
                    "instructions": {
                        "type": "string",
                        "description": "Actionable Markdown runbook / prompt executed when the automation fires (required when creating)."
                    },
                    "triggers": {
                        "type": "array",
                        "description": "One or more triggers. Supports once (`run_at` RFC3339 timestamp with local timezone offset), cron (5-field or 6-field in UTC), interval (every_secs >= 15), event (wildcard topics), watch-folder, and manual.",
                        "items": {
                            "type": "object",
                            "required": ["type"],
                            "properties": {
                                "type": { "type": "string", "enum": ["once", "cron", "interval", "event", "watch-folder", "manual"] },
                                "run_at": { "type": "string" },
                                "expression": { "type": "string" },
                                "every_secs": { "type": "integer" },
                                "topic": { "type": "string" },
                                "path": { "type": "string" },
                                "patterns": { "type": "array", "items": { "type": "string" } },
                                "debounce_secs": { "type": "integer" }
                            }
                        }
                    },
                    "enabled": { "type": "boolean", "description": "Whether the automation is active (default true on create)." },
                    "archived": { "type": "boolean", "description": "Optional archive flag." },
                    "permission_mode": { "type": "string", "enum": ["manual", "assisted", "allow-all"] },
                    "agent_mode": { "type": "string", "enum": ["interactive", "plan", "autopilot"] },
                    "fresh_thread_per_run": { "type": "boolean", "description": "Create a fresh thread per run (default true)." },
                    "max_steps": { "type": "integer", "description": "Max steps per run (1..50, default 10)." },
                    "mcp_servers": {
                        "type": "array",
                        "items": { "type": "string" }
                    },
                    "model": { "type": "string" },
                    "working_directory": { "type": "string" },
                    "allow_one_time_specialist": {
                        "type": "boolean",
                        "description": "Must be explicitly true only for a genuine one-off scheduled specialist job (never for simple personal reminders — use `jarvis_create_tasks`)."
                    },
                    "overwrite_existing": {
                        "type": "boolean",
                        "description": "Set true to update an existing specialist with the same canonical slug in place."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_toggle_automation",
            "Enable or Disable Automation",
            "Enable or disable an existing Jarvis automation/agent and reconcile the live scheduler immediately.",
            json!({
                "type": "object",
                "required": ["id", "enabled"],
                "properties": {
                    "id": { "type": "string", "description": "Automation/agent ID." },
                    "enabled": { "type": "boolean", "description": "Set true to enable, false to pause/disable." }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_archive_automation",
            "Archive or Unarchive Automation",
            "Archive or unarchive an existing Jarvis automation on disk, reconciling the live scheduler immediately. Archiving disables scheduling while preserving run history; unarchiving re-enables it.",
            json!({
                "type": "object",
                "required": ["agent_id", "archived"],
                "properties": {
                    "agent_id": { "type": "string", "description": "Automation/agent ID to archive or unarchive." },
                    "archived": { "type": "boolean", "description": "Set true to archive (pause & keep history), false to unarchive & re-enable." }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_trigger_agent",
            "Run or Delegate to Agent",
            "Trigger a specialist agent or automation run immediately (supports custom prompt, dry_run, fresh_thread, and optional wait_secs to collect quick results synchronously).",
            json!({
                "type": "object",
                "required": ["agent_id"],
                "properties": {
                    "agent_id": { "type": "string", "description": "Target specialist agent or automation ID." },
                    "prompt": { "type": "string", "description": "Optional prompt / task instructions for the agent." },
                    "thread_id": { "type": "string", "description": "Optional existing thread ID to run inside." },
                    "fresh_thread": { "type": "boolean", "description": "Override whether to spawn a fresh thread." },
                    "dry_run": { "type": "boolean", "description": "If true, run in dry-run analysis mode without side effects." },
                    "wait_secs": {
                        "type": "integer",
                        "description": "Optional seconds (0..30, default 0) to wait for the run to finish or pause before returning its result."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_delete_automation",
            "Delete Automation",
            "Permanently delete an automation/agent directory and reconcile the live scheduler. Cannot delete the primary `jarvis` agent. Always requires explicit user approval.",
            json!({
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string", "description": "Automation/agent ID to delete." }
                }
            }),
            true,
            false,
        ),
        // ---- Guided Workforce Specialist Lifecycle Tools (Phase 1/2) ----
        spec(
            "jarvis_workforce_list_templates",
            "List Workforce Archetype Templates",
            "List the built-in starter archetype templates (`engineer`, `researcher`, `sentinel`, `analyst`, `custom`) with their least-privilege default AutonomyTier, budget profile, permissions, memory scope, and recommended tools.",
            json!({ "type": "object", "properties": {} }),
            true,
            true,
        ),
        spec(
            "jarvis_workforce_draft_specialist",
            "Draft Persistent Specialist",
            "Step 2 of the guided specialist lifecycle: validate canonical slug uniqueness, block one-time personal reminder sprawl (route simple reminders to `jarvis_create_tasks`), check MCP availability without silently enabling disabled MCPs, apply archetype defaults (`researcher`/`sentinel` -> `observe`; `engineer`/`analyst`/`custom` -> `recommend`), and save `agents/<id>/AGENT.md` with `draft: true, enabled: false`.",
            json!({
                "type": "object",
                "required": ["name", "instructions"],
                "properties": {
                    "id": { "type": "string", "description": "Optional kebab-case slug (canonicalized automatically; date/timestamp suffixes stripped)." },
                    "name": { "type": "string", "description": "Human-readable specialist name." },
                    "description": { "type": "string", "description": "Concise one-sentence description of the recurring job." },
                    "archetype": {
                        "type": "string",
                        "enum": ["engineer", "researcher", "sentinel", "analyst", "custom"],
                        "description": "Starter archetype preset (default 'custom')."
                    },
                    "autonomy_tier": {
                        "type": "string",
                        "enum": ["observe", "recommend", "execute"],
                        "description": "Optional explicit AutonomyTier (defaults to archetype preset)."
                    },
                    "instructions": { "type": "string", "description": "Markdown runbook instructions for this specialist." },
                    "triggers": { "type": "array", "items": { "type": "object" } },
                    "mcp_servers": { "type": "array", "items": { "type": "string" } },
                    "tools": { "type": "array", "items": { "type": "string" } },
                    "permissions": { "type": "object" },
                    "default_budget": { "type": "object" },
                    "memory_scope": { "type": "object" },
                    "model": { "type": "string" },
                    "working_directory": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "overwrite_existing": { "type": "boolean", "description": "Set true to update an existing specialist in place." },
                    "allow_one_time_specialist": { "type": "boolean", "description": "Must be explicitly true to bypass reminder anti-sprawl guardrail." }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_workforce_dry_run_specialist",
            "Dry-Run Specialist (Observe Mode)",
            "Step 3 of the guided specialist lifecycle: execute a safe forced-`Observe` dry-run turn for a drafted or existing specialist, collect observed tools, policy warnings, missing/disabled MCPs, and persist `last_dry_run_at` / `last_dry_run_passed` into `AGENT.md`.",
            json!({
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string", "description": "Specialist ID to dry-run." },
                    "prompt": { "type": "string", "description": "Optional sample prompt for the dry-run test." },
                    "working_directory": { "type": "string", "description": "Optional working directory override." },
                    "wait_secs": { "type": "integer", "description": "Seconds to wait for the dry-run to finish (default 15, max 30)." }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_workforce_activate_specialist",
            "Activate Drafted Specialist",
            "Step 4 of the guided specialist lifecycle: promote a drafted specialist (`draft: false`, `enabled: enable_triggers`) and reconcile the live background scheduler immediately. Activating with `autonomy_tier_override: execute` (or activating an `execute`-tier specialist) requires explicit user approval.",
            json!({
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string", "description": "Specialist ID to activate." },
                    "enable_triggers": { "type": "boolean", "description": "Enable scheduled/event triggers immediately (default true)." },
                    "autonomy_tier_override": {
                        "type": "string",
                        "enum": ["observe", "recommend", "execute"],
                        "description": "Optional AutonomyTier override applied upon activation ('execute' is approval-gated)."
                    },
                    "note": { "type": "string", "description": "Optional activation note." }
                }
            }),
            true,
            false,
        ),
    ]
}

pub(crate) fn tool_list_agents(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let include_disabled = opt_bool(args, "include_disabled").unwrap_or(true);
    let summaries = rt.list_agent_summaries();
    let mut items = Vec::new();
    let mut enabled_count = 0usize;

    for summary in &summaries {
        if summary.enabled {
            enabled_count += 1;
        }
        if !include_disabled && !summary.enabled {
            continue;
        }
        let rec = rt
            .get_agent(&summary.id)
            .ok()
            .map(|def| rt.build_automation_record(&def));
        items.push(json!({
            "id": summary.id,
            "name": summary.name,
            "description": summary.description,
            "enabled": summary.enabled,
            "archived": summary.archived,
            "archived_at": summary.archived_at,
            "draft": summary.draft,
            "archetype": summary.archetype,
            "autonomy_tier": summary.autonomy_tier,
            "last_dry_run_at": summary.last_dry_run_at,
            "last_dry_run_passed": summary.last_dry_run_passed,
            "active_mission_count": summary.active_mission_count,
            "is_one_time": summary.is_one_time,
            "is_primary_assistant": summary.id == "jarvis",
            "provider": summary.provider,
            "model": rec.as_ref().and_then(|r| r.model.clone()),
            "triggers": summary.triggers,
            "mcp_servers": summary.mcp_servers,
            "permission_mode": rec.as_ref().map(|r| r.permission_mode.clone()),
            "agent_mode": rec.as_ref().map(|r| r.agent_mode.clone()),
            "next_run_at": rec.as_ref().and_then(|r| r.next_run_at),
            "active_run_id": rec.as_ref().and_then(|r| r.active_run_id.clone()),
            "total_runs": rec.as_ref().map(|r| r.total_runs).unwrap_or(0),
            "failed_runs": rec.as_ref().map(|r| r.failed_runs).unwrap_or(0),
            "last_run": rec.as_ref().and_then(|r| r.last_run.clone()),
        }));
    }

    Ok(json!({
        "total_agents": summaries.len(),
        "enabled_agents": enabled_count,
        "automations_count": summaries.iter().filter(|a| a.id != "jarvis").count(),
        "agents": items,
        "summary": format!("{} total agents ({} enabled)", summaries.len(), enabled_count),
    }))
}

pub(crate) fn tool_get_automation(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let raw_id = opt_str(args, "id").ok_or_else(|| anyhow!("`id` is required"))?;
    let id = sanitize_agent_id(raw_id);
    if id.is_empty() {
        return Err(anyhow!("invalid automation/agent id `{raw_id}`"));
    }
    let record = rt.get_automation(&id)?;
    Ok(json!({
        "automation": record,
        "summary": format!("Loaded `{}` ({})", record.name, if record.enabled { "enabled" } else { "disabled" }),
    }))
}

fn parse_triggers_arg(val: &Value) -> Result<Vec<TriggerSpec>> {
    let arr = val
        .as_array()
        .ok_or_else(|| anyhow!("`triggers` must be an array"))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let spec: TriggerSpec = serde_json::from_value(item.clone())
            .map_err(|err| anyhow!("invalid trigger entry `{item}`: {err}"))?;
        out.push(spec);
    }
    Ok(out)
}

pub(crate) fn tool_upsert_automation(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let explicit_id = opt_str(args, "id").map(sanitize_agent_id);
    let name_arg = opt_str(args, "name");

    let candidate_id = match explicit_id.filter(|s| !s.is_empty()) {
        Some(id) => id,
        None => {
            let name = name_arg.ok_or_else(|| {
                anyhow!("either `id` (for update) or `name` (for create) is required")
            })?;
            slugify_automation_id(name)
        }
    };

    if candidate_id.is_empty() {
        return Err(anyhow!(
            "could not derive a valid automation id (use letters, digits, hyphens)"
        ));
    }
    if candidate_id == "jarvis" {
        return Err(anyhow!(
            "`jarvis` is reserved for the primary assistant and cannot be overwritten via automation upsert"
        ));
    }

    let existing = rt.get_agent(&candidate_id).ok();
    let is_update = existing.is_some();

    let name = name_arg
        .map(|s| s.to_string())
        .or_else(|| existing.as_ref().map(|a| a.meta.name.clone()))
        .ok_or_else(|| anyhow!("`name` is required when creating a new automation"))?;

    let instructions = opt_str(args, "instructions")
        .map(|s| s.to_string())
        .or_else(|| existing.as_ref().map(|a| a.instructions.clone()))
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            anyhow!("`instructions` (runbook/prompt) is required when creating a new automation")
        })?;

    let description = args
        .get("description")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .or_else(|| existing.as_ref().map(|a| a.meta.description.clone()))
        .unwrap_or_default();

    let triggers = if let Some(t_val) = args.get("triggers") {
        let parsed = parse_triggers_arg(t_val)?;
        if parsed.is_empty() {
            vec![TriggerSpec::Manual]
        } else {
            parsed
        }
    } else if let Some(ref ex) = existing {
        ex.meta.triggers.clone()
    } else {
        vec![TriggerSpec::Manual]
    };

    if let Err(err) = validate_triggers(&triggers) {
        return Err(anyhow!("{err}"));
    }

    // Wire creation through `workforce::builder` anti-sprawl guardrails:
    // 1. Block one-time personal reminders (route to `jarvis_create_tasks`).
    // 2. Block duplicate canonical/timestamp-suffixed slugs (e.g. `brush-teeth-reminder-20261222`).
    if !is_update {
        let allow_one_time = opt_bool(args, "allow_one_time_specialist").unwrap_or(false);
        let overwrite_existing = opt_bool(args, "overwrite_existing").unwrap_or(false);
        let canonical = canonicalize_specialist_id(&candidate_id);

        let existing_agents: Vec<AgentDefinition> = rt
            .agents
            .read()
            .map(|g| g.values().cloned().collect())
            .unwrap_or_default();

        let sprawl_req = DraftSpecialistRequest {
            id: Some(candidate_id.clone()),
            name: name.clone(),
            description: description.clone(),
            archetype: None,
            autonomy_tier: None,
            instructions: instructions.clone(),
            triggers: triggers.clone(),
            mcp_servers: opt_string_vec(args, "mcp_servers").unwrap_or_default(),
            tools: Vec::new(),
            permissions: None,
            default_budget: None,
            memory_scope: None,
            model: None,
            working_directory: None,
            tags: Vec::new(),
            allow_one_time_specialist: allow_one_time,
            overwrite_existing,
        };

        match check_anti_sprawl(&sprawl_req, &existing_agents) {
            SprawlCheckOutcome::Clean => {}
            SprawlCheckOutcome::ReminderSprawlWarning { message } => {
                return Err(anyhow!("sprawl_guardrail: {message}"));
            }
            SprawlCheckOutcome::DuplicateCandidate {
                existing_id,
                recommendation,
                ..
            } => {
                return Err(anyhow!(
                    "duplicate_specialist `{existing_id}`: {recommendation}"
                ));
            }
        }

        if !overwrite_existing && !canonical.is_empty() && canonical != candidate_id {
            return Err(anyhow!(
                "sprawl_guardrail: timestamp- or version-suffixed automation id `{candidate_id}` is blocked (canonical slug: `{canonical}`). Use `jarvis_create_tasks` for personal reminders, or reuse the canonical specialist id `{canonical}`."
            ));
        }
    }

    let requested_enabled = opt_bool(args, "enabled")
        .or_else(|| existing.as_ref().map(|a| a.meta.enabled))
        .unwrap_or(true);
    let now_utc = chrono::Utc::now();
    let has_future_once = triggers.iter().any(|t| match t {
        TriggerSpec::Once { run_at } => chrono::DateTime::parse_from_rfc3339(run_at.trim())
            .map(|dt| dt.with_timezone(&chrono::Utc) > now_utc)
            .unwrap_or(false),
        _ => false,
    });
    let (archived, archived_at, enabled) = match opt_bool(args, "archived") {
        Some(true) => (
            true,
            existing
                .as_ref()
                .and_then(|a| a.meta.archived_at.clone())
                .or_else(|| Some(now_utc.to_rfc3339())),
            false,
        ),
        Some(false) => (false, None, requested_enabled),
        None => {
            let was_archived = existing.as_ref().map(|a| a.meta.archived).unwrap_or(false);
            if was_archived && requested_enabled && has_future_once {
                (false, None, true)
            } else {
                (
                    was_archived,
                    existing.as_ref().and_then(|a| a.meta.archived_at.clone()),
                    if was_archived { false } else { requested_enabled },
                )
            }
        }
    };

    let permission_mode = opt_str(args, "permission_mode")
        .map(normalize_permission_mode)
        .or_else(|| existing.as_ref().and_then(|a| a.meta.permission_mode.clone()))
        .or_else(|| Some("assisted".to_string()));

    let agent_mode = opt_str(args, "agent_mode")
        .map(normalize_agent_mode)
        .or_else(|| existing.as_ref().and_then(|a| a.meta.agent_mode.clone()))
        .or_else(|| Some("autopilot".to_string()));

    let fresh_thread_per_run = opt_bool(args, "fresh_thread_per_run")
        .or_else(|| existing.as_ref().and_then(|a| a.meta.fresh_thread_per_run))
        .unwrap_or(true);

    let max_steps = opt_usize(args, "max_steps")
        .or_else(|| existing.as_ref().map(|a| a.meta.max_steps))
        .unwrap_or(10)
        .clamp(1, 50);

    let mcp_servers = opt_string_vec(args, "mcp_servers")
        .or_else(|| existing.as_ref().map(|a| a.meta.mcp_servers.clone()))
        .unwrap_or_default();

    let model = if args.get("model").is_some() {
        opt_str(args, "model").map(|s| s.to_string())
    } else {
        existing.as_ref().and_then(|a| a.meta.model.clone())
    };

    let working_directory = if args.get("working_directory").is_some() {
        opt_str(args, "working_directory").map(|s| s.to_string())
    } else {
        existing
            .as_ref()
            .and_then(|a| a.meta.working_directory.clone())
    };

    let dir = PathBuf::from(&rt.cfg.daemon.agents_dir).join(&candidate_id);
    let path = dir.join("AGENT.md");

    let def = AgentDefinition {
        meta: AgentFrontmatter {
            id: candidate_id.clone(),
            name: name.clone(),
            version: existing
                .as_ref()
                .map(|a| a.meta.version.clone())
                .unwrap_or_else(|| "1.0.0".to_string()),
            description,
            enabled,
            provider: existing.as_ref().and_then(|a| a.meta.provider.clone()),
            model,
            working_directory,
            permission_mode,
            agent_mode,
            fresh_thread_per_run: Some(fresh_thread_per_run),
            max_steps,
            triggers,
            mcp_servers,
            tools: existing
                .as_ref()
                .map(|a| a.meta.tools.clone())
                .unwrap_or_default(),
            skills: existing
                .as_ref()
                .map(|a| a.meta.skills.clone())
                .unwrap_or_default(),
            disabled_skills: existing
                .as_ref()
                .map(|a| a.meta.disabled_skills.clone())
                .unwrap_or_default(),
            permissions: existing
                .as_ref()
                .map(|a| a.meta.permissions.clone())
                .unwrap_or_default(),
            archived,
            archived_at,
            archetype: existing.as_ref().and_then(|a| a.meta.archetype),
            autonomy_tier: existing.as_ref().and_then(|a| a.meta.autonomy_tier),
            default_budget: existing.as_ref().and_then(|a| a.meta.default_budget.clone()),
            memory_scope: existing.as_ref().and_then(|a| a.meta.memory_scope.clone()),
            tags: existing
                .as_ref()
                .map(|a| a.meta.tags.clone())
                .unwrap_or_default(),
            draft: existing.as_ref().map(|a| a.meta.draft).unwrap_or(false),
            last_dry_run_at: existing
                .as_ref()
                .and_then(|a| a.meta.last_dry_run_at.clone()),
            last_dry_run_passed: existing.as_ref().and_then(|a| a.meta.last_dry_run_passed),
            personality: existing.as_ref().and_then(|a| a.meta.personality.clone()),
            voice: existing.as_ref().and_then(|a| a.meta.voice.clone()),
        },
        instructions,
        source_path: path.clone(),
    };

    let markdown = def.to_markdown_string()?;
    fs::create_dir_all(&dir)?;
    fs::write(&path, markdown)?;
    rt.reload_agents()?;

    let record = rt.get_automation(&candidate_id)?;
    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.automation_updated",
        json!({
            "id": record.id,
            "action": if is_update { "updated" } else { "created" },
            "enabled": record.enabled,
        }),
    );

    Ok(json!({
        "action": if is_update { "updated" } else { "created" },
        "automation": record,
        "summary": format!(
            "{} automation `{}` ({})",
            if is_update { "Updated" } else { "Created" },
            name,
            if enabled { "enabled" } else { "disabled" }
        ),
    }))
}

pub(crate) fn tool_toggle_automation(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let raw_id = opt_str(args, "id").ok_or_else(|| anyhow!("`id` is required"))?;
    let id = sanitize_agent_id(raw_id);
    if id.is_empty() || id == "jarvis" {
        return Err(anyhow!("invalid automation id `{raw_id}`"));
    }
    let enabled =
        opt_bool(args, "enabled").ok_or_else(|| anyhow!("`enabled` boolean is required"))?;

    let mut def = rt.get_agent(&id)?;
    def.meta.enabled = enabled;
    if enabled {
        def.meta.archived = false;
        def.meta.archived_at = None;
    }
    let markdown = def.to_markdown_string()?;
    let path = PathBuf::from(&rt.cfg.daemon.agents_dir)
        .join(&id)
        .join("AGENT.md");
    fs::write(&path, markdown)?;
    rt.reload_agents()?;

    let record = rt.get_automation(&id)?;
    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.automation_toggled",
        json!({ "id": record.id, "enabled": record.enabled }),
    );
    Ok(json!({
        "toggled": true,
        "automation": record,
        "summary": format!(
            "{} automation `{}`",
            if enabled { "Enabled" } else { "Disabled" },
            record.name
        ),
    }))
}

pub(crate) fn tool_archive_automation(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let raw_id = opt_str(args, "agent_id")
        .or_else(|| opt_str(args, "id"))
        .ok_or_else(|| anyhow!("`agent_id` is required"))?;
    let id = sanitize_agent_id(raw_id);
    if id.is_empty() || id == "jarvis" {
        return Err(anyhow!("invalid automation id `{raw_id}`"));
    }
    let archived =
        opt_bool(args, "archived").ok_or_else(|| anyhow!("`archived` boolean is required"))?;

    rt.archive_automation_on_disk(&id, archived)?;
    let record = rt.get_automation(&id)?;
    Ok(json!({
        "archived": record.archived,
        "automation": record,
        "summary": format!(
            "{} automation `{}`",
            if archived { "Archived" } else { "Unarchived" },
            record.name
        ),
    }))
}

pub(crate) async fn tool_trigger_agent(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let agent_id = opt_str(args, "agent_id").ok_or_else(|| anyhow!("`agent_id` is required"))?;
    if agent_id == "jarvis" && opt_str(args, "thread_id") == Some(ctx.thread_id.as_str()) {
        return Err(anyhow!(
            "cannot trigger `jarvis` recursively on the current thread"
        ));
    }
    let prompt = opt_str(args, "prompt").map(|s| s.to_string());
    let thread_id = opt_str(args, "thread_id").map(|s| s.to_string());
    let fresh_thread = opt_bool(args, "fresh_thread");
    let dry_run = opt_bool(args, "dry_run").unwrap_or(false);
    let wait_secs = opt_usize(args, "wait_secs").unwrap_or(0).min(30);

    let agent_name = rt
        .get_agent(agent_id)
        .map(|a| a.meta.name)
        .unwrap_or_else(|_| agent_id.to_string());

    let run = rt
        .trigger_agent_with_fresh_thread(
            agent_id,
            prompt,
            thread_id,
            fresh_thread,
            "jarvis_tool",
            ctx.correlation.next_hop(&ctx.run_id),
            dry_run,
            Vec::new(),
        )
        .await?;

    if wait_secs == 0 {
        return Ok(json!({
            "delegated_to": agent_id,
            "agent_name": agent_name,
            "run_id": run.id,
            "thread_id": run.thread_id,
            "status": run.status.as_str(),
            "dry_run": dry_run,
            "summary": format!("Triggered `{agent_name}` (run `{}`)", run.id),
        }));
    }

    let deadline = Instant::now() + Duration::from_secs(wait_secs as u64);
    let mut latest_run = run.clone();
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(350)).await;
        if let Ok(Some(cur)) = rt.db.get_run(&run.id) {
            latest_run = cur;
            if latest_run.status != RunStatus::Running {
                break;
            }
        }
    }

    let latest_reply = rt
        .db
        .list_messages(&latest_run.thread_id, 20)
        .ok()
        .and_then(|msgs| {
            msgs.into_iter()
                .rev()
                .find(|m| m.role == "assistant")
                .map(|m| truncate_str(&m.content, 4000))
        });

    Ok(json!({
        "delegated_to": agent_id,
        "agent_name": agent_name,
        "run_id": latest_run.id,
        "thread_id": latest_run.thread_id,
        "status": latest_run.status.as_str(),
        "steps_taken": latest_run.steps_taken,
        "error": latest_run.error,
        "assistant_reply": latest_reply,
        "still_running": latest_run.status == RunStatus::Running,
        "summary": format!("{} ({})", agent_name, latest_run.status.as_str()),
    }))
}

pub(crate) fn tool_delete_automation(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let raw_id = opt_str(args, "id").ok_or_else(|| anyhow!("`id` is required"))?;
    let id = sanitize_agent_id(raw_id);
    if id.is_empty() || id == "jarvis" {
        return Err(anyhow!("invalid automation id `{raw_id}`"));
    }
    let dir = PathBuf::from(&rt.cfg.daemon.agents_dir).join(&id);
    if !dir.exists() {
        return Err(anyhow!("automation `{id}` not found"));
    }
    fs::remove_dir_all(&dir)?;
    rt.reload_agents()?;
    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.automation_deleted",
        json!({ "id": id }),
    );
    Ok(json!({
        "deleted": true,
        "id": id,
        "summary": format!("Deleted automation `{id}`"),
    }))
}

// ---------------------------------------------------------------------------
// Guided Workforce Specialist Tools
// ---------------------------------------------------------------------------

pub(crate) fn tool_workforce_list_templates() -> Result<Value> {
    let templates = builtin_archetypes();
    Ok(json!({
        "count": templates.len(),
        "templates": templates,
        "summary": format!("Listed {} built-in specialist archetype templates", templates.len()),
    }))
}

pub(crate) fn tool_workforce_draft_specialist(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let name = opt_str(args, "name")
        .ok_or_else(|| anyhow!("`name` is required"))?
        .to_string();
    let instructions = args
        .get("instructions")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("`instructions` is required"))?
        .to_string();
    let description = args
        .get("description")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or_default()
        .to_string();

    let triggers = if let Some(t_val) = args.get("triggers") {
        parse_triggers_arg(t_val)?
    } else {
        vec![TriggerSpec::Manual]
    };
    if let Err(err) = validate_triggers(&triggers) {
        return Err(anyhow!("{err}"));
    }

    let archetype = match opt_str(args, "archetype") {
        Some(raw) => Some(ArchetypeId::from_db(raw).ok_or_else(|| {
            anyhow!("invalid `archetype` `{raw}` (expected engineer, researcher, sentinel, analyst, or custom)")
        })?),
        None => None,
    };
    let autonomy_tier = opt_str(args, "autonomy_tier").map(AutonomyTier::from_db);
    let permissions = match args.get("permissions") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            serde_json::from_value::<AgentPermissions>(v.clone())
                .map_err(|err| anyhow!("invalid `permissions`: {err}"))?,
        ),
    };
    let default_budget = match args.get("default_budget") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            serde_json::from_value::<SpecialistBudgetDefaults>(v.clone())
                .map_err(|err| anyhow!("invalid `default_budget`: {err}"))?,
        ),
    };
    let memory_scope = match args.get("memory_scope") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            serde_json::from_value::<MemoryScopeConfig>(v.clone())
                .map_err(|err| anyhow!("invalid `memory_scope`: {err}"))?,
        ),
    };

    let req = DraftSpecialistRequest {
        id: opt_str(args, "id").map(str::to_string),
        name,
        description,
        archetype,
        autonomy_tier,
        instructions,
        triggers,
        mcp_servers: opt_string_vec(args, "mcp_servers").unwrap_or_default(),
        tools: opt_string_vec(args, "tools").unwrap_or_default(),
        permissions,
        default_budget,
        memory_scope,
        model: opt_str(args, "model").map(str::to_string),
        working_directory: opt_str(args, "working_directory").map(str::to_string),
        tags: opt_string_vec(args, "tags").unwrap_or_default(),
        allow_one_time_specialist: opt_bool(args, "allow_one_time_specialist").unwrap_or(false),
        overwrite_existing: opt_bool(args, "overwrite_existing").unwrap_or(false),
    };

    let existing: Vec<AgentDefinition> = rt
        .agents
        .read()
        .map(|g| g.values().cloned().collect())
        .unwrap_or_default();
    let mcps = rt.mcp_servers_snapshot();

    let result = draft_specialist(
        Path::new(&rt.cfg.daemon.agents_dir),
        &req,
        &existing,
        &mcps,
    )?;
    rt.reload_agents()?;

    let _ = rt.bus.publish(BusEvent::new(
        format!("workforce.specialist.{}", result.specialist_id),
        EventKind::SpecialistUpdated,
        Some(result.specialist_id.clone()),
        Some(ctx.thread_id.clone()),
        Some(ctx.run_id.clone()),
        ctx.correlation.clone(),
        json!({
            "specialist_id": result.specialist_id,
            "action": result.action,
            "draft": true,
        }),
    ));
    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.specialist_drafted",
        json!({ "id": result.specialist_id, "action": result.action }),
    );

    let automation = rt.get_automation(&result.specialist_id)?;
    Ok(json!({
        "action": result.action,
        "specialist_id": result.specialist_id,
        "draft": true,
        "enabled": false,
        "automation": automation,
        "warnings": result.warnings,
        "missing_or_disabled_mcps": result.missing_or_disabled_mcps,
        "next_step": format!(
            "Run `jarvis_workforce_dry_run_specialist` with id `{}` to verify behavior in safe Observe mode before activating.",
            result.specialist_id
        ),
        "summary": format!(
            "Drafted specialist `{}` (draft=true, enabled=false, autonomy={})",
            result.specialist_id,
            result.agent.resolved_autonomy_tier().as_str()
        ),
    }))
}

pub(crate) async fn tool_workforce_dry_run_specialist(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let raw_id = opt_str(args, "id")
        .or_else(|| opt_str(args, "specialist_id"))
        .ok_or_else(|| anyhow!("`id` is required"))?;
    let id = sanitize_agent_id(raw_id);
    if id.is_empty() || id == "jarvis" {
        return Err(anyhow!("invalid specialist id `{raw_id}`"));
    }

    let agent = rt.get_agent(&id)?;
    let prompt = opt_str(args, "prompt").map(str::to_string).or_else(|| {
        Some(format!(
            "Dry-run verification for specialist `{}`. Inspect your inputs and outline the exact actions you would take without mutating external systems.",
            agent.meta.name
        ))
    });
    let wait_secs = opt_usize(args, "wait_secs").unwrap_or(15).clamp(1, 30);

    // Check for missing or disabled MCP servers declared by the specialist
    let available_mcps = rt.mcp_servers_snapshot();
    let mut missing_or_disabled_mcps = Vec::new();
    let mut warnings = Vec::new();
    for m in &agent.meta.mcp_servers {
        match available_mcps.iter().find(|s| s.name == *m) {
            None => {
                missing_or_disabled_mcps.push(m.clone());
                warnings.push(format!("MCP `{m}` is not configured in mcp.json."));
            }
            Some(s) if !s.enabled => {
                missing_or_disabled_mcps.push(m.clone());
                warnings.push(format!("MCP `{m}` is disabled globally."));
            }
            Some(_) => {}
        }
    }

    let started = Instant::now();
    let run = rt
        .trigger_agent_with_fresh_thread(
            &id,
            prompt,
            None,
            Some(true),
            "dry_run",
            ctx.correlation.next_hop(&ctx.run_id),
            true,
            Vec::new(),
        )
        .await?;

    let deadline = Instant::now() + Duration::from_secs(wait_secs as u64);
    let mut latest_run = run.clone();
    while Instant::now() < deadline {
        if let Ok(Some(cur)) = rt.db.get_run(&run.id) {
            latest_run = cur;
            if latest_run.status != RunStatus::Running {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let events = rt.db.list_events_for_run(&run.id, 200).unwrap_or_default();
    let mut observed_tools = Vec::new();
    let mut would_require_approval = Vec::new();
    let mut would_be_denied = Vec::new();
    for ev in &events {
        match ev.kind {
            EventKind::ToolCallStarted => {
                if let Some(name) = ev
                    .payload
                    .get("tool_name")
                    .or_else(|| ev.payload.get("tool"))
                    .and_then(|v| v.as_str())
                {
                    if !observed_tools.iter().any(|t| t == name) {
                        observed_tools.push(name.to_string());
                    }
                }
            }
            EventKind::ApprovalRequested => {
                if let Some(name) = ev
                    .payload
                    .get("approval")
                    .and_then(|a| a.get("tool_name"))
                    .and_then(|v| v.as_str())
                {
                    if !would_require_approval.iter().any(|t| t == name) {
                        would_require_approval.push(name.to_string());
                    }
                }
            }
            EventKind::PolicyDecisionRecorded => {
                if ev.payload.get("outcome").and_then(|v| v.as_str()) == Some("deny") {
                    if let Some(name) = ev.payload.get("tool_name").and_then(|v| v.as_str()) {
                        if !would_be_denied.iter().any(|t| t == name) {
                            would_be_denied.push(name.to_string());
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let tokens_used = rt
        .db
        .get_run_usage(&run.id)
        .ok()
        .flatten()
        .map(|u| u.total_tokens)
        .unwrap_or(0);
    let duration_ms = started.elapsed().as_millis() as u64;
    let passed = latest_run.status == RunStatus::Completed && latest_run.error.is_none();
    if let Some(ref err) = latest_run.error {
        warnings.push(format!("Dry-run reported error: {err}"));
    }

    let _ = record_dry_run_outcome(Path::new(&rt.cfg.daemon.agents_dir), &id, passed);
    let _ = rt.reload_agents();

    let summary = if passed {
        format!(
            "Dry-run passed for `{id}` ({} tool(s) observed, {} missing/disabled MCP(s))",
            observed_tools.len(),
            missing_or_disabled_mcps.len()
        )
    } else {
        format!(
            "Dry-run ended with status `{}` for `{id}`",
            latest_run.status.as_str()
        )
    };

    let report = DryRunReport {
        specialist_id: id.clone(),
        run_id: latest_run.id.clone(),
        thread_id: latest_run.thread_id.clone(),
        passed,
        summary: summary.clone(),
        observed_tools,
        would_require_approval,
        would_be_denied,
        missing_or_disabled_mcps,
        tokens_used,
        duration_ms,
        warnings,
    };

    let _ = rt.bus.publish(BusEvent::new(
        format!("workforce.specialist.{id}"),
        EventKind::SpecialistUpdated,
        Some(id.clone()),
        Some(ctx.thread_id.clone()),
        Some(ctx.run_id.clone()),
        ctx.correlation.clone(),
        json!({
            "specialist_id": id,
            "action": "dry_run",
            "passed": passed,
            "run_id": latest_run.id,
        }),
    ));

    Ok(json!({
        "report": report,
        "summary": summary,
    }))
}

pub(crate) fn tool_workforce_activate_specialist(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let raw_id = opt_str(args, "id")
        .or_else(|| opt_str(args, "specialist_id"))
        .ok_or_else(|| anyhow!("`id` is required"))?;
    let id = sanitize_agent_id(raw_id);
    if id.is_empty() || id == "jarvis" {
        return Err(anyhow!("invalid specialist id `{raw_id}`"));
    }

    let req = ActivateSpecialistRequest {
        enable_triggers: opt_bool(args, "enable_triggers").unwrap_or(true),
        autonomy_tier_override: opt_str(args, "autonomy_tier_override")
            .or_else(|| opt_str(args, "autonomy_tier"))
            .map(AutonomyTier::from_db),
        note: opt_str(args, "note").map(str::to_string),
    };

    let activated = activate_specialist(Path::new(&rt.cfg.daemon.agents_dir), &id, &req)?;
    rt.reload_agents()?;
    let automation = rt.get_automation(&id)?;

    let _ = rt.bus.publish(BusEvent::new(
        format!("workforce.specialist.{id}"),
        EventKind::SpecialistUpdated,
        Some(id.clone()),
        Some(ctx.thread_id.clone()),
        Some(ctx.run_id.clone()),
        ctx.correlation.clone(),
        json!({
            "specialist_id": id,
            "action": "activated",
            "enabled": activated.meta.enabled,
            "autonomy_tier": activated.resolved_autonomy_tier(),
        }),
    ));
    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.specialist_activated",
        json!({ "id": id, "enabled": activated.meta.enabled }),
    );

    Ok(json!({
        "activated": true,
        "specialist_id": id,
        "draft": false,
        "enabled": activated.meta.enabled,
        "autonomy_tier": activated.resolved_autonomy_tier(),
        "automation": automation,
        "summary": format!(
            "Activated specialist `{}` (enabled={}, autonomy={})",
            activated.meta.name,
            activated.meta.enabled,
            activated.resolved_autonomy_tier().as_str()
        ),
    }))
}
