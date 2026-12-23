use crate::db::{parse_task_timestamp, CreateThreadOptions, TaskQueryFilter};
use crate::harness::HarnessCustomToolSpec;
use crate::mcp_store::probe_mcp_server;
use crate::runtime::AgentRuntime;
use crate::scheduler::validate_triggers;
use anyhow::{anyhow, Result};
use jarvis_core::config::McpServerConfig;
use jarvis_core::{
    AddSwarmWorkerRequest, AgentDefinition, AgentFrontmatter, ApprovalStatus, BusEvent,
    CorrelationContext, CreateSwarmRequest, CreateTaskItem, CreateTasksRequest, EventKind,
    MergeSwarmWorktreeRequest, RunRecord, RunStatus, TriggerSpec, UpdateTaskRequest,
    UpdateThreadRequest,
};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct AppToolContext {
    pub agent_id: String,
    pub thread_id: String,
    pub run_id: String,
    pub correlation: CorrelationContext,
}

impl From<&AppToolContext> for crate::execution::ports::AppToolCallContext {
    fn from(ctx: &AppToolContext) -> Self {
        Self {
            agent_id: ctx.agent_id.clone(),
            thread_id: ctx.thread_id.clone(),
            run_id: ctx.run_id.clone(),
            mission_id: None,
            correlation: ctx.correlation.clone(),
        }
    }
}

/// Concrete `ToolExecutor` implementation wired into `AgentRuntime` at startup, breaking the
/// `execution <-> app_tools` dependency cycle.
pub struct AppToolRegistry {
    rt: Arc<AgentRuntime>,
}

impl AppToolRegistry {
    pub fn new(rt: Arc<AgentRuntime>) -> Self {
        Self { rt }
    }
}

#[async_trait::async_trait]
impl crate::execution::ports::ToolExecutor for AppToolRegistry {
    fn specs_for_spec(
        &self,
        spec: &crate::workforce::EffectiveCapabilitySpec,
    ) -> Vec<HarnessCustomToolSpec> {
        let all = all_app_tool_specs();
        if spec.allowed_app_tools.contains("*") {
            return all;
        }
        all.into_iter()
            .filter(|t| {
                spec.allowed_app_tools.contains(&t.name)
                    && !spec
                        .permissions
                        .denied_tools
                        .iter()
                        .any(|p| crate::policy::glob_matches(p, &t.name))
            })
            .collect()
    }

    async fn execute(
        &self,
        ctx: &crate::execution::ports::AppToolCallContext,
        tool_name: &str,
        arguments: &Value,
    ) -> Result<Value> {
        let legacy_ctx = AppToolContext {
            agent_id: ctx.agent_id.clone(),
            thread_id: ctx.thread_id.clone(),
            run_id: ctx.run_id.clone(),
            correlation: ctx.correlation.clone(),
        };
        execute_app_tool(&self.rt, &legacy_ctx, tool_name, arguments).await
    }
}

const READ_AND_MEMORY_TOOLS: &[&str] = &[
    "jarvis_system_status",
    "jarvis_list_threads",
    "jarvis_get_thread_messages",
    "jarvis_list_agents",
    "jarvis_get_automation",
    "jarvis_list_subagents",
    "jarvis_review_traces",
    "jarvis_list_pending_gates",
    "jarvis_list_mcps",
    "jarvis_memory_search",
    "jarvis_memory_save",
    "jarvis_memory_delete",
    "jarvis_kb_overview",
    "jarvis_kb_read",
    "jarvis_kb_write",
    "jarvis_kb_ingest",
    "jarvis_kb_lint",
    "jarvis_swarm_read_board",
    "jarvis_swarm_read_worker",
    "jarvis_swarm_worktree_diff",
    "jarvis_swarm_post",
    "jarvis_list_tasks",
    "jarvis_emit_event",
];

/// Returns all Jarvis native control-plane & memory/KB tool specs available to the given agent.
/// - The primary `jarvis` assistant receives the full Jarvis app control-plane suite.
/// - Specialist agents & automations receive Memory/KB tools + read-only observability tools
///   (plus any additional `jarvis_*` tools explicitly listed in their AGENT.md `tools`).
pub fn harness_specs_for_agent(agent: &AgentDefinition) -> Vec<HarnessCustomToolSpec> {
    let all = all_app_tool_specs();
    if agent.meta.id == "jarvis" {
        return all;
    }
    all.into_iter()
        .filter(|spec| {
            READ_AND_MEMORY_TOOLS.contains(&spec.name.as_str())
                || agent.meta.tools.iter().any(|t| {
                    t == &spec.name
                        || t == "*"
                        || (spec.name == "jarvis_send_teams_notification"
                            && t == "teams_post_message")
                })
        })
        .collect()
}

/// Evaluates whether a Jarvis control-plane app tool call requires explicit human approval
/// before execution. Enforced directly inside `jarvisd` across all thread permission modes
/// (`manual`, `assisted`, and `allow-all`) so agents cannot silently override user-disabled
/// MCP servers, escalate thread permissions, or execute destructive deletions.
pub fn app_tool_approval_reason(
    rt: &AgentRuntime,
    ctx: &AppToolContext,
    tool_name: &str,
    args: &Value,
) -> Option<String> {
    match tool_name {
        "jarvis_delete_mcp" => {
            let name = opt_str(args, "name").unwrap_or("<unknown>");
            Some(format!(
                "Permanently delete MCP server `{name}` from mcp.json"
            ))
        }
        "jarvis_delete_thread" => {
            let tid = opt_str(args, "thread_id").unwrap_or("<unknown>");
            Some(format!("Permanently delete thread `{tid}`"))
        }
        "jarvis_delete_automation" => {
            let id = opt_str(args, "id").unwrap_or("<unknown>");
            Some(format!("Permanently delete automation `{id}`"))
        }
        "jarvis_kb_delete" => {
            let path = opt_str(args, "path").unwrap_or("<unknown>");
            Some(format!("Delete Knowledge Base page `{path}`"))
        }
        "jarvis_send_teams_notification" => {
            let auto_approved = rt
                .get_agent(&ctx.agent_id)
                .map(|a| {
                    a.meta.permissions.auto_approve_tools.iter().any(|t| {
                        t == "jarvis_send_teams_notification" || t == "teams_post_message"
                    })
                })
                .unwrap_or(false);
            if auto_approved {
                None
            } else {
                let title = opt_str(args, "title").unwrap_or("Jarvis Notification");
                let preview = opt_str(args, "summary")
                    .map(|s| truncate_str(s, 90))
                    .unwrap_or_default();
                Some(if preview.is_empty() {
                    format!("Send Microsoft Teams notification `{title}`")
                } else {
                    format!("Send Microsoft Teams notification `{title}`: {preview}")
                })
            }
        }
        "jarvis_manage_mcp" => {
            let action = opt_str(args, "action").unwrap_or("");
            let name = opt_str(args, "name").unwrap_or("<unknown>");
            let apply_thread = opt_bool(args, "apply_to_current_thread").unwrap_or(false);
            let thread_suffix = if apply_thread {
                " and update current thread"
            } else {
                ""
            };
            match action {
                "toggle" => {
                    let verb = match opt_bool(args, "enabled") {
                        Some(true) => "Enable",
                        Some(false) => "Disable",
                        None => "Toggle",
                    };
                    Some(format!("{verb} MCP server `{name}`{thread_suffix}"))
                }
                "add" => Some(format!(
                    "Add MCP server `{name}` to mcp.json{thread_suffix}"
                )),
                "update" => Some(format!(
                    "Update MCP server `{name}` configuration{thread_suffix}"
                )),
                "check" => {
                    let srv = rt.mcp_store.get(name)?;
                    let attached_to_thread = rt
                        .db
                        .get_thread(&ctx.thread_id)
                        .ok()
                        .flatten()
                        .map(|t| t.enabled_mcp_servers.iter().any(|m| m == name))
                        .unwrap_or(false);
                    if !srv.enabled || !attached_to_thread {
                        Some(format!(
                            "Live-probe disabled or unattached MCP server `{name}`"
                        ))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        }
        "jarvis_manage_thread" => {
            let action = opt_str(args, "action").unwrap_or("");
            let mut reasons: Vec<String> = Vec::new();
            match action {
                "update" => {
                    let thread_id = opt_str(args, "thread_id").unwrap_or(&ctx.thread_id);
                    let existing = rt.db.get_thread(thread_id).ok().flatten();
                    if let Some(requested_mcps) = opt_string_vec(args, "enabled_mcp_servers") {
                        let requested_set: BTreeSet<String> =
                            requested_mcps.into_iter().collect();
                        let current_set: BTreeSet<String> = existing
                            .as_ref()
                            .map(|t| t.enabled_mcp_servers.iter().cloned().collect())
                            .unwrap_or_default();
                        if requested_set != current_set {
                            let added: Vec<String> =
                                requested_set.difference(&current_set).cloned().collect();
                            let removed: Vec<String> =
                                current_set.difference(&requested_set).cloned().collect();
                            if !added.is_empty() && !removed.is_empty() {
                                reasons.push(format!(
                                    "change MCP servers on thread `{thread_id}` (+[{}], -[{}])",
                                    added.join(", "),
                                    removed.join(", ")
                                ));
                            } else if !added.is_empty() {
                                reasons.push(format!(
                                    "attach MCP server(s) [{}] to thread `{thread_id}`",
                                    added.join(", ")
                                ));
                            } else if !removed.is_empty() {
                                reasons.push(format!(
                                    "detach MCP server(s) [{}] from thread `{thread_id}`",
                                    removed.join(", ")
                                ));
                            }
                        }
                    }
                    if let Some(raw_pm) = opt_str(args, "permission_mode") {
                        let new_pm = normalize_permission_mode(raw_pm);
                        let old_pm = existing
                            .as_ref()
                            .map(|t| t.permission_mode.as_str())
                            .unwrap_or("unknown");
                        if new_pm != old_pm {
                            reasons.push(format!(
                                "change thread `{thread_id}` permission mode from `{old_pm}` to `{new_pm}`"
                            ));
                        }
                    }
                    if !reasons.is_empty() {
                        Some(format!("Modify thread settings: {}", reasons.join("; ")))
                    } else {
                        None
                    }
                }
                "create" => {
                    if opt_str(args, "permission_mode")
                        .map(normalize_permission_mode)
                        .as_deref()
                        == Some("allow-all")
                    {
                        reasons.push("permission mode `allow-all`".to_string());
                    }
                    if let Some(requested_mcps) = opt_string_vec(args, "enabled_mcp_servers") {
                        let disabled_req: Vec<String> = requested_mcps
                            .into_iter()
                            .filter(|name| {
                                rt.mcp_store
                                    .get(name)
                                    .map(|s| !s.enabled)
                                    .unwrap_or(false)
                            })
                            .collect();
                        if !disabled_req.is_empty() {
                            reasons.push(format!(
                                "disabled MCP server(s) [{}]",
                                disabled_req.join(", ")
                            ));
                        }
                    }
                    if !reasons.is_empty() {
                        Some(format!(
                            "Create thread with elevated settings: {}",
                            reasons.join("; ")
                        ))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn spec(
    name: &str,
    title: &str,
    description: &str,
    parameters: Value,
    skip_permission: bool,
    idempotent: bool,
) -> HarnessCustomToolSpec {
    HarnessCustomToolSpec {
        name: name.to_string(),
        title: Some(title.to_string()),
        description: description.to_string(),
        parameters,
        skip_permission,
        idempotent,
    }
}

pub fn all_app_tool_specs() -> Vec<HarnessCustomToolSpec> {
    vec![
        // ---- System & Providers ----
        spec(
            "jarvis_system_status",
            "Jarvis System Status",
            "Inspect Jarvis daemon health, active harness, configured LLM providers & models, evaluator metrics, active runs/subagents counts, pending approvals/clarifications, loaded agents count, enabled MCPs, Knowledge Base stats, shared browser status, and current thread context.",
            json!({
                "type": "object",
                "properties": {
                    "refresh_models": {
                        "type": "boolean",
                        "description": "Set true to live-refresh model catalogs from configured providers (default false)."
                    }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_select_provider",
            "Select LLM Provider/Model",
            "Switch the active default LLM provider and/or model in Jarvis live without restarting jarvisd.",
            json!({
                "type": "object",
                "required": ["provider"],
                "properties": {
                    "provider": {
                        "type": "string",
                        "description": "Provider id (e.g. 'copilot', 'gemini', 'openai_compat', or a custom provider id)."
                    },
                    "model": {
                        "type": "string",
                        "description": "Optional model id to activate on that provider."
                    }
                }
            }),
            true,
            false,
        ),
        // ---- Threads & Sessions ----
        spec(
            "jarvis_list_threads",
            "List Jarvis Threads",
            "List Jarvis conversation threads with live activity status (which threads currently have active/running/waiting runs, last run status, message count, working directory, permission_mode, agent_mode, enabled MCP servers, and model). Use this to answer what other threads are active.",
            json!({
                "type": "object",
                "properties": {
                    "active_only": {
                        "type": "boolean",
                        "description": "If true, only return threads that currently have an active or waiting run."
                    },
                    "agent_id": {
                        "type": "string",
                        "description": "Optional agent id filter (e.g. 'jarvis', 'daily-briefing')."
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum number of threads to return (default 30, max 100)."
                    }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_get_thread_messages",
            "Read Thread Messages",
            "Read recent messages and tool steps from a specific Jarvis thread so you can review or summarize activity in another thread.",
            json!({
                "type": "object",
                "required": ["thread_id"],
                "properties": {
                    "thread_id": {
                        "type": "string",
                        "description": "Target thread ID."
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Number of most recent messages to return (default 25, max 100)."
                    }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_manage_thread",
            "Manage Jarvis Thread",
            "Create a new thread, update thread settings (title, working_directory, permission_mode, agent_mode, enabled_mcp_servers, model), send a message to wake/instruct another thread, or cancel active runs on a thread. Changing `enabled_mcp_servers` or `permission_mode` requires explicit user approval — never attach disabled/unattached MCP servers or escalate permission modes proactively without the user asking.",
            json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["create", "update", "send_message", "cancel"],
                        "description": "Operation to perform."
                    },
                    "thread_id": {
                        "type": "string",
                        "description": "Target thread ID. Required for send_message and cancel; defaults to the current thread for update."
                    },
                    "agent_id": {
                        "type": "string",
                        "description": "Owner agent ID for action='create' (default 'jarvis')."
                    },
                    "title": { "type": "string" },
                    "working_directory": { "type": "string" },
                    "permission_mode": {
                        "type": "string",
                        "enum": ["manual", "assisted", "allow-all"]
                    },
                    "agent_mode": {
                        "type": "string",
                        "enum": ["interactive", "plan", "autopilot"]
                    },
                    "enabled_mcp_servers": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "List of MCP server names enabled for this thread."
                    },
                    "model": { "type": "string" },
                    "message": {
                        "type": "string",
                        "description": "Message prompt to post for action='send_message'."
                    },
                    "dry_run": {
                        "type": "boolean",
                        "description": "Dry-run flag for action='send_message'."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Optional reason for action='cancel'."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_delete_thread",
            "Delete Jarvis Thread",
            "Permanently delete a Jarvis thread (canceling any active runs and deleting its harness session). Cannot delete the currently executing thread. Always requires explicit user approval.",
            json!({
                "type": "object",
                "required": ["thread_id"],
                "properties": {
                    "thread_id": { "type": "string", "description": "Thread ID to delete." }
                }
            }),
            true,
            false,
        ),
        // ---- Agents & Automations ----
        spec(
            "jarvis_list_agents",
            "List Agents & Automations",
            "List all loaded Jarvis agents and automations with total/enabled counts, descriptions, schedules/triggers, next_run_at, active_run_id, last_run, run counts, and configured MCP servers.",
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
            "Create a new Jarvis automation/agent or update an existing one by writing its AGENT.md, validating all cron/interval/event/watch-folder/once triggers, reloading agents, and reconciling the live background scheduler immediately. On update, omitted fields preserve existing values. For one-time reminders or single-run tasks, ALWAYS use `{ \"type\": \"once\", \"run_at\": \"<RFC3339 timestamp with local offset>\" }` — Jarvis runs it once at that exact time and automatically archives it so the user can inspect what happened. NEVER use cron or ask the automation to disable itself.",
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
                        "description": "One or more triggers. Supports once (`run_at` RFC3339 timestamp with local timezone offset — auto-archives after running once), cron (5-field 'min hour dom month dow' or 6-field 'sec min hour dom month dow' in UTC), interval (every_secs >= 15), event (wildcard topics like 'inbox.outlook.*', 'agent.<id>.completed', or '**'), watch-folder (local directory `path`, optional glob `patterns` like ['*.pdf', '*.md'], optional `debounce_secs` 2..300 default 5), and manual.",
                        "items": {
                            "type": "object",
                            "required": ["type"],
                            "properties": {
                                "type": { "type": "string", "enum": ["once", "cron", "interval", "event", "watch-folder", "manual"] },
                                "run_at": { "type": "string", "description": "RFC3339 timestamp with local timezone offset (e.g. '2026-12-22T22:00:00+05:30') when type='once'." },
                                "expression": { "type": "string", "description": "Cron expression when type='cron'." },
                                "every_secs": { "type": "integer", "description": "Polling interval in seconds (>= 15) when type='interval'." },
                                "topic": { "type": "string", "description": "Event bus topic pattern when type='event' (supports wildcards like 'inbox.outlook.*' or 'agent.<id>.completed')." },
                                "path": { "type": "string", "description": "Local folder path to watch when type='watch-folder'." },
                                "patterns": {
                                    "type": "array",
                                    "items": { "type": "string" },
                                    "description": "Optional filename glob patterns when type='watch-folder' (e.g. ['*.pdf', '*.md', 'meeting-*.txt']). Empty matches all regular files."
                                },
                                "debounce_secs": {
                                    "type": "integer",
                                    "description": "Optional debounce stability window in seconds (2..300, default 5) when type='watch-folder'."
                                }
                            }
                        }
                    },
                    "enabled": { "type": "boolean", "description": "Whether the automation is active (default true on create)." },
                    "archived": { "type": "boolean", "description": "Optional archive flag. Archived automations are paused and kept for history." },
                    "permission_mode": { "type": "string", "enum": ["manual", "assisted", "allow-all"] },
                    "agent_mode": { "type": "string", "enum": ["interactive", "plan", "autopilot"] },
                    "fresh_thread_per_run": { "type": "boolean", "description": "Create a fresh thread per run (default true)." },
                    "max_steps": { "type": "integer", "description": "Max steps per run (1..50, default 10)." },
                    "mcp_servers": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "MCP server names to attach to this automation."
                    },
                    "model": { "type": "string", "description": "Optional model override." },
                    "working_directory": { "type": "string", "description": "Optional working directory override." }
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
        // ---- Subagents, Traces, Runs & Approvals ----
        spec(
            "jarvis_list_subagents",
            "Inspect Subagents & Active Runs",
            "List running or historical subagents (with status, model, tool calls, duration, tokens) plus currently active top-level agent runs across all threads. Pass `subagent_id` to inspect a specific subagent's full prompt, tool calls, and output.",
            json!({
                "type": "object",
                "properties": {
                    "subagent_id": {
                        "type": "string",
                        "description": "Optional subagent record ID to inspect in full detail."
                    },
                    "status": {
                        "type": "string",
                        "enum": ["running", "completed", "failed", "canceled"],
                        "description": "Optional status filter."
                    },
                    "thread_id": { "type": "string", "description": "Optional thread ID filter." },
                    "run_id": { "type": "string", "description": "Optional parent run ID filter." },
                    "limit": { "type": "integer", "description": "Max subagent records to return (default 30, max 100)." }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_review_traces",
            "Review Workflow Traces & Run Audits",
            "Review recent Jarvis workflow traces (correlated runs, statuses, durations, errors, tool-call summaries) OR pass `run_id` to inspect the full secret-redacted audit bundle for a single run (messages, tool steps, approvals, clarifications, subagents, events).",
            json!({
                "type": "object",
                "properties": {
                    "run_id": {
                        "type": "string",
                        "description": "If provided, returns the full redacted audit bundle for this specific run ID."
                    },
                    "status": {
                        "type": "string",
                        "description": "Optional trace status filter (e.g. 'failed', 'running', 'completed', 'waiting_approval', 'canceled')."
                    },
                    "agent_id": { "type": "string", "description": "Optional agent ID filter." },
                    "thread_id": { "type": "string", "description": "Optional thread ID filter." },
                    "limit": { "type": "integer", "description": "Max traces to return when run_id is omitted (default 15, max 50)." }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_manage_run",
            "Manage Run / Traces",
            "Cancel an active run, replay a historical run (defaults to dry_run=true), or clean up orphaned trace events.",
            json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["cancel", "replay", "cleanup_orphaned_traces"]
                    },
                    "run_id": {
                        "type": "string",
                        "description": "Target run ID (required for cancel and replay)."
                    },
                    "dry_run": {
                        "type": "boolean",
                        "description": "For replay: whether to replay in safe dry-run mode (default true)."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Optional cancellation reason for action='cancel'."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_list_pending_gates",
            "List Pending Approvals & Clarifications",
            "Inspect human-in-the-loop permission approvals and clarification questions across all Jarvis threads.",
            json!({
                "type": "object",
                "properties": {
                    "pending_only": {
                        "type": "boolean",
                        "description": "If true (default), return only pending items; if false, include recent history."
                    },
                    "limit": { "type": "integer", "description": "Max items per category (default 30)." }
                }
            }),
            true,
            true,
        ),
        // ---- MCP Servers / Integrations ----
        spec(
            "jarvis_list_mcps",
            "List MCP Servers",
            "List all MCP servers configured in Jarvis mcp.json with transport type, enabled state, health status, discovered tools, command/args/url, env var names (redacted), and whether each server is enabled on the current thread.",
            json!({ "type": "object", "properties": {} }),
            true,
            true,
        ),
        spec(
            "jarvis_manage_mcp",
            "Configure or Probe MCP Server",
            "Add, update, toggle, or live-probe an MCP server in Jarvis mcp.json. Use `${env:VAR_NAME}` placeholders for API keys/tokens rather than hardcoding secrets. Set `apply_to_current_thread: true` to also enable/disable it in the current thread. IMPORTANT: Adding, updating, toggling, or probing a disabled/unattached MCP server requires explicit user approval. NEVER call this proactively to re-enable a disabled MCP server just because a user's task would use it — tell the user the MCP server is disabled and ask for their permission first.",
            json!({
                "type": "object",
                "required": ["action", "name"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["add", "update", "toggle", "check"],
                        "description": "Operation to perform."
                    },
                    "name": { "type": "string", "description": "MCP server name/ID (letters, digits, '-', '_', '.')." },
                    "enabled": { "type": "boolean", "description": "Enable/disable server globally." },
                    "apply_to_current_thread": {
                        "type": "boolean",
                        "description": "If true, also attach (when enabled) or detach (when disabled) this MCP server on the current thread."
                    },
                    "transport_type": { "type": "string", "enum": ["stdio", "http", "sse"] },
                    "command": { "type": "string", "description": "Executable for stdio MCP (e.g. 'npx', 'uvx', 'node')." },
                    "args": { "type": "array", "items": { "type": "string" } },
                    "url": { "type": "string", "description": "Endpoint URL for http/sse MCP." },
                    "headers": { "type": "object", "additionalProperties": { "type": "string" } },
                    "env": { "type": "object", "additionalProperties": { "type": "string" } },
                    "cwd": { "type": "string" },
                    "tools": { "type": "array", "items": { "type": "string" } },
                    "timeout_ms": { "type": "integer" },
                    "description": { "type": "string" },
                    "category": { "type": "string" }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_delete_mcp",
            "Delete MCP Server",
            "Permanently remove an MCP server entry from Jarvis mcp.json. Always requires explicit user approval.",
            json!({
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string", "description": "MCP server name to delete." }
                }
            }),
            true,
            false,
        ),
        // ---- Memory & Personal Knowledge Base (LLM Wiki) ----
        spec(
            "jarvis_memory_search",
            "Search Memory & Knowledge Base",
            "Fast unified recall across both atomic SQLite memories (user preferences, facts, conventions) AND the Personal Knowledge Base (LLM Wiki pages & raw sources). Call this before answering questions about the user's preferences, projects, people, or past decisions.",
            json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Search keywords or phrase. Omit or leave empty to list recent atomic memories."
                    },
                    "scope": {
                        "type": "string",
                        "description": "Optional memory scope filter (e.g. 'global', 'jarvis', or a specific agent ID)."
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
            "Persist a concise, durable user preference, personal fact, convention, or standing correction in SQLite memory (automatically mirrored into `wiki/preferences/remembered-facts.md` and `index.md`). Use clean namespaced keys (e.g. `pref.response_style`, `user.role`, `stack.package_manager`) and update existing keys instead of duplicating. Never store secrets or one-off noise.",
            json!({
                "type": "object",
                "required": ["key", "value"],
                "properties": {
                    "key": { "type": "string", "description": "Stable concise key (e.g. 'pref.code_style', 'user.timezone')." },
                    "value": { "type": "string", "description": "Concise, self-contained factual statement." },
                    "scope": {
                        "type": "string",
                        "description": "Memory scope (default 'global' for user-wide facts, or an agent ID for agent-specific state)."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_memory_delete",
            "Delete Atomic Memory",
            "Delete an obsolete or retracted atomic memory by `id` or by `key` (+ optional `scope`, default 'global').",
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Memory record UUID." },
                    "key": { "type": "string", "description": "Memory key to delete when id is not provided." },
                    "scope": { "type": "string", "description": "Memory scope when deleting by key (default 'global')." }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_kb_overview",
            "Knowledge Base Overview",
            "Inspect the Personal Knowledge Base (LLM Wiki) catalog, graph statistics (wiki/raw counts, links, orphans, broken links), `index.md`, and optionally recent `log.md` entries or `SCHEMA.md`.",
            json!({
                "type": "object",
                "properties": {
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
            "Read a Markdown page from the Personal Knowledge Base (e.g. `wiki/projects/jarvis.md`, `wiki/preferences/work-style.md`, `raw/...`, `index.md`, `SCHEMA.md`) along with its metadata, outbound `[[wikilinks]]`, and backlinks.",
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
            "Create or update a structured Markdown wiki page under `wiki/` (categories: `wiki/preferences/`, `wiki/projects/`, `wiki/entities/`, `wiki/concepts/`, `wiki/syntheses/`). Automatically validates `raw/` immutability, rebuilds `index.md`, appends to `log.md`, and reports any broken `[[wikilinks]]`. Always include YAML frontmatter (`title`, `summary`, `tags`, `updated`) and cross-link related pages with `[[wikilinks]]`.",
            json!({
                "type": "object",
                "required": ["path", "content"],
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Relative wiki path (e.g. 'wiki/projects/jarvis.md' or 'wiki/preferences/work-style.md')."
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
            "Run a structural health audit on the Personal Knowledge Base to detect broken `[[wikilinks]]`, orphan pages, stub pages, and uncompiled `raw/` sources.",
            json!({ "type": "object", "properties": {} }),
            true,
            true,
        ),
        spec(
            "jarvis_kb_delete",
            "Delete Knowledge Base Page",
            "Delete an obsolete page from the Personal Knowledge Base (protects `SCHEMA.md`, `index.md`, and `log.md`), rebuilds `index.md`, and logs the removal. Always requires explicit user approval.",
            json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "description": "Relative path of the page to delete." }
                }
            }),
            true,
            false,
        ),
        // ---- Notifications ----
        spec(
            "jarvis_send_teams_notification",
            "Send Microsoft Teams Notification",
            "Send a formatted Adaptive Card v1.4 message directly to the configured Microsoft Teams webhook (stored securely in Jarvis Settings -> Secrets / Notifications). Use this directly whenever asked to send a Teams notification — never enable Playwright or browser automation for Teams notifications. Requires explicit user approval before posting unless auto-approved for the agent.",
            json!({
                "type": "object",
                "required": ["title", "summary"],
                "properties": {
                    "title": {
                        "type": "string",
                        "description": "Concise card heading/title."
                    },
                    "summary": {
                        "type": "string",
                        "description": "Main notification message body (supports basic Markdown)."
                    },
                    "severity": {
                        "type": "string",
                        "enum": ["info", "success", "warning", "error"],
                        "description": "Optional accent color level (default 'info')."
                    },
                    "facts": {
                        "type": "array",
                        "description": "Optional key/value metadata rows displayed in a FactSet.",
                        "items": {
                            "type": "object",
                            "required": ["title", "value"],
                            "properties": {
                                "title": { "type": "string" },
                                "value": { "type": "string" }
                            }
                        }
                    },
                    "include_thread_link": {
                        "type": "boolean",
                        "description": "Include an 'Open in Jarvis' deep-link button to the current thread (default true)."
                    }
                }
            }),
            true,
            false,
        ),
        // ---- Multi-Agent Swarm Orchestration ----
        spec(
            "jarvis_swarm_create",
            "Create Agent Swarm",
            "Create a new multi-agent Jarvis Swarm with a shared message board so you can spawn and coordinate parallel specialist workers.",
            json!({
                "type": "object",
                "required": ["goal"],
                "properties": {
                    "title": {
                        "type": "string",
                        "description": "Optional short title for the swarm (auto-derived from goal if omitted)."
                    },
                    "goal": {
                        "type": "string",
                        "description": "Clear overall goal for the swarm."
                    },
                    "working_directory": {
                        "type": "string",
                        "description": "Optional workspace path (defaults to current thread's working directory)."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_swarm_add_worker",
            "Add Swarm Worker",
            "Spawn a worker inside an active Jarvis Swarm under a unique roster_name, backed by a dedicated thread (and optional isolated git worktree), and post its initial brief on the shared board.",
            json!({
                "type": "object",
                "required": ["swarm_id", "roster_name", "brief"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "roster_name": {
                        "type": "string",
                        "description": "Short lowercase worker name (e.g. 'backend', 'frontend', 'verifier'; max 24 chars)."
                    },
                    "agent_id": {
                        "type": "string",
                        "description": "Optional Jarvis Agent Studio agent ID (defaults to 'jarvis')."
                    },
                    "role": {
                        "type": "string",
                        "description": "Optional human-readable role label (e.g. 'Backend Engineer')."
                    },
                    "model": {
                        "type": "string",
                        "description": "Optional model override for this worker."
                    },
                    "workspace_mode": {
                        "type": "string",
                        "enum": ["inherit", "worktree"],
                        "description": "'inherit' shares the swarm workspace (good for readers/verifiers); 'worktree' creates an isolated git worktree for parallel code editing."
                    },
                    "brief": {
                        "type": "string",
                        "description": "Self-contained assignment specifying what this worker owns, what not to touch, and what done looks like."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_swarm_post",
            "Post to Swarm Board",
            "Post a message to a swarm's shared message board. Mentioning `@<roster_name>` or `@all` automatically wakes those workers with unread board messages.",
            json!({
                "type": "object",
                "required": ["swarm_id", "sender", "content"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "sender": {
                        "type": "string",
                        "description": "Sender identity (e.g. 'coordinator' or your own worker roster_name)."
                    },
                    "content": {
                        "type": "string",
                        "description": "Message body. Include `@<roster_name>` or `@all` to wake peers, and `[done]` when completing your task."
                    },
                    "kind": {
                        "type": "string",
                        "enum": ["brief", "update", "done", "review", "user_steer"],
                        "description": "Message kind (default 'update')."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_swarm_read_board",
            "Read Swarm Board",
            "Read a swarm's current roster (worker statuses, summaries, worktrees) and shared message board history (optionally filtered with `since_seq`).",
            json!({
                "type": "object",
                "required": ["swarm_id"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "since_seq": {
                        "type": "integer",
                        "description": "Only return messages with seq greater than this sequence number."
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Max messages to return (default 50, max 200)."
                    }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_swarm_read_worker",
            "Read Swarm Worker Transcript",
            "Read a specific swarm worker's full conversation, reasoning, and tool calls from its dedicated thread (useful for synthesizing detailed results or peer review).",
            json!({
                "type": "object",
                "required": ["swarm_id", "worker"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "worker": {
                        "type": "string",
                        "description": "Worker roster_name (with or without leading '@') or worker ID."
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Max most-recent messages to return (default 40, max 100)."
                    }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_swarm_update_status",
            "Update Swarm Status",
            "Transition a Jarvis Swarm's lifecycle status (e.g. mark it 'completed' once all worker outputs are verified, or 'paused'/'active'/'failed').",
            json!({
                "type": "object",
                "required": ["swarm_id", "status"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "status": {
                        "type": "string",
                        "enum": ["active", "paused", "completed", "failed"],
                        "description": "New swarm status."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_swarm_stop_worker",
            "Stop Swarm Worker",
            "Cancel any active run on a swarm worker and mark it stopped.",
            json!({
                "type": "object",
                "required": ["swarm_id", "worker_id"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "worker_id": {
                        "type": "string",
                        "description": "Worker ID or roster_name to stop."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_swarm_stop_swarm",
            "Stop Entire Swarm",
            "Atomically stop a Jarvis Swarm: cancel all active/blocked worker runs, deny any pending worker approvals, mark workers stopped, and transition the swarm status (defaults to 'paused').",
            json!({
                "type": "object",
                "required": ["swarm_id"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Optional short reason for stopping the swarm."
                    },
                    "status": {
                        "type": "string",
                        "enum": ["paused", "completed", "failed"],
                        "description": "Optional target swarm status (defaults to 'paused')."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_swarm_retry_worker",
            "Retry Swarm Worker",
            "Immediately revive and retry a failed, stopped, or waiting swarm worker on its existing persistent thread (auto-resuming a paused swarm if needed).",
            json!({
                "type": "object",
                "required": ["swarm_id", "worker"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "worker": {
                        "type": "string",
                        "description": "Worker roster_name (with or without leading '@') or worker ID."
                    },
                    "instruction": {
                        "type": "string",
                        "description": "Optional follow-up or recovery instruction to post when waking the worker."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_swarm_worktree_diff",
            "Inspect Swarm Worktree Diff",
            "Inspect changed files, diff stats, commits ahead, and unified diff for a swarm worker running in an isolated git worktree.",
            json!({
                "type": "object",
                "required": ["swarm_id", "worker"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "worker": {
                        "type": "string",
                        "description": "Worker roster_name (with or without leading '@') or worker ID."
                    }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_swarm_merge_worktree",
            "Merge Swarm Worktree",
            "Commit any pending changes in a swarm worker's isolated git worktree and cherry-pick its commits into the main swarm workspace (approval-gated).",
            json!({
                "type": "object",
                "required": ["swarm_id", "worker"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "worker": {
                        "type": "string",
                        "description": "Worker roster_name (with or without leading '@') or worker ID."
                    },
                    "commit_message": {
                        "type": "string",
                        "description": "Optional commit message if the worktree has uncommitted changes."
                    },
                    "cleanup_worktree": {
                        "type": "boolean",
                        "description": "If true, remove the isolated git worktree after a successful merge (default false)."
                    }
                }
            }),
            false,
            false,
        ),
        spec(
            "jarvis_swarm_set_worker_model",
            "Switch Swarm Worker Model",
            "Switch a swarm worker's model live mid-swarm (updates both the worker record and its underlying thread for subsequent turns without triggering an extra turn).",
            json!({
                "type": "object",
                "required": ["swarm_id", "worker", "model"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "worker": {
                        "type": "string",
                        "description": "Worker roster_name (with or without leading '@') or worker ID."
                    },
                    "model": {
                        "type": "string",
                        "description": "New model identifier to use for the worker."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Optional short reason noted on the swarm board (e.g. 'quota fallback')."
                    }
                }
            }),
            true,
            false,
        ),
        // ---- Native Tasks & Smart Reminders ----
        spec(
            "jarvis_create_tasks",
            "Create Tasks",
            "Create one or more personal tasks/to-dos with optional due dates, smart reminders, priority, project, and tags. Accepts either `{ tasks: [...] }` for bulk capture or a single top-level `{ title, ... }` object. Use this instead of creating AGENT.md automations for personal tasks and reminders.",
            json!({
                "type": "object",
                "properties": {
                    "tasks": {
                        "type": "array",
                        "description": "List of tasks to create in bulk.",
                        "items": {
                            "type": "object",
                            "required": ["title"],
                            "properties": {
                                "title": { "type": "string", "description": "Short, actionable task title." },
                                "notes": { "type": "string", "description": "Optional details or context." },
                                "priority": { "type": "string", "enum": ["urgent", "high", "medium", "low"] },
                                "due_at": { "type": "string", "description": "Optional due timestamp (RFC-3339 with local offset or YYYY-MM-DD)." },
                                "remind_at": { "type": "string", "description": "Optional explicit reminder timestamp (RFC-3339 with local offset or YYYY-MM-DD). Defaults to due_at if omitted." },
                                "project": { "type": "string", "description": "Optional project/area name." },
                                "tags": { "type": "array", "items": { "type": "string" } },
                                "notify_teams": { "type": "boolean", "description": "Whether to also send a Microsoft Teams reminder when due (default true)." }
                            }
                        }
                    },
                    "title": { "type": "string", "description": "Single-task shorthand: task title." },
                    "notes": { "type": "string" },
                    "priority": { "type": "string", "enum": ["urgent", "high", "medium", "low"] },
                    "due_at": { "type": "string" },
                    "remind_at": { "type": "string" },
                    "project": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "notify_teams": { "type": "boolean" }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_list_tasks",
            "List Tasks",
            "Query and filter native Jarvis tasks (open, overdue, due today, no due date, by priority/project/tag/search) and return accurate summary counts.",
            json!({
                "type": "object",
                "properties": {
                    "status": {
                        "type": "string",
                        "description": "Filter by status: 'open' (default: todo, in_progress, waiting), 'all', 'todo', 'in_progress', 'waiting', 'done', or 'canceled'."
                    },
                    "overdue_only": { "type": "boolean", "description": "If true, only return open tasks whose due_at is in the past." },
                    "due_before": { "type": "string", "description": "Return tasks due on or before this timestamp (RFC-3339 or YYYY-MM-DD)." },
                    "due_after": { "type": "string", "description": "Return tasks due on or after this timestamp (RFC-3339 or YYYY-MM-DD)." },
                    "no_due_date": { "type": "boolean", "description": "If true, only return tasks with no due_at." },
                    "priority": { "type": "string", "enum": ["urgent", "high", "medium", "low"] },
                    "project": { "type": "string" },
                    "tag": { "type": "string" },
                    "search": { "type": "string", "description": "Case-insensitive substring search across title, notes, project, and tags." },
                    "limit": { "type": "integer", "description": "Maximum number of tasks to return (default 50)." }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_update_task",
            "Update Task",
            "Update, complete, reopen, reschedule, or snooze an existing task by its ID or title.",
            json!({
                "type": "object",
                "required": ["id_or_title"],
                "properties": {
                    "id_or_title": { "type": "string", "description": "Exact task ID, exact title, or unique open title substring." },
                    "title": { "type": "string" },
                    "notes": { "type": "string" },
                    "status": { "type": "string", "enum": ["todo", "in_progress", "waiting", "done", "canceled"] },
                    "priority": { "type": "string", "enum": ["urgent", "high", "medium", "low"] },
                    "due_at": { "type": "string", "description": "New due timestamp (RFC-3339 or YYYY-MM-DD), or empty string '' to clear." },
                    "remind_at": { "type": "string", "description": "New reminder timestamp (RFC-3339 or YYYY-MM-DD), or empty string '' to clear." },
                    "snooze_minutes": { "type": "integer", "description": "Snooze reminder by N minutes from now (resets reminded_at)." },
                    "project": { "type": "string", "description": "New project name, or empty string '' to clear." },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "notify_teams": { "type": "boolean" }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_delete_task",
            "Delete Task",
            "Permanently delete a task by its ID or title.",
            json!({
                "type": "object",
                "required": ["id_or_title"],
                "properties": {
                    "id_or_title": { "type": "string", "description": "Exact task ID, exact title, or unique open title substring." }
                }
            }),
            true,
            false,
        ),
        // ---- Event Bus (Conditional Agent-to-Agent Events) ----
        spec(
            "jarvis_emit_event",
            "Emit Custom Event",
            "Publish a custom domain event on the Jarvis EventBus to conditionally trigger downstream subscribed automations (e.g. 'alert.prod.anomaly' or 'review.needs_security'). Reserved internal prefixes (control_plane., swarm., task., agent., thread., approval., clarification.) are rejected. Pass `external_id` to preserve thread continuity across follow-up events on downstream agents.",
            json!({
                "type": "object",
                "required": ["topic"],
                "properties": {
                    "topic": {
                        "type": "string",
                        "description": "Dot-separated custom event topic using [a-z0-9._-] (e.g. 'alert.prod.anomaly', 'review.needs_security')."
                    },
                    "summary": {
                        "type": "string",
                        "description": "Optional human-readable summary of the event."
                    },
                    "external_id": {
                        "type": "string",
                        "description": "Optional correlation/entity key (e.g. ticket ID or incident ID) so downstream agents continue in one persistent thread."
                    },
                    "payload": {
                        "type": "object",
                        "description": "Optional structured JSON object payload attached to the event."
                    }
                }
            }),
            true,
            false,
        ),
    ]
}

pub async fn execute_app_tool(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolContext,
    tool_name: &str,
    args: &Value,
) -> Result<Value> {
    match tool_name {
        "jarvis_system_status" => tool_system_status(rt, ctx, args).await,
        "jarvis_select_provider" => tool_select_provider(rt, ctx, args),
        "jarvis_list_threads" => tool_list_threads(rt, ctx, args),
        "jarvis_get_thread_messages" => tool_get_thread_messages(rt, args),
        "jarvis_manage_thread" => tool_manage_thread(rt, ctx, args).await,
        "jarvis_delete_thread" => tool_delete_thread(rt, ctx, args).await,
        "jarvis_list_agents" => tool_list_agents(rt, args),
        "jarvis_get_automation" => tool_get_automation(rt, args),
        "jarvis_upsert_automation" => tool_upsert_automation(rt, ctx, args),
        "jarvis_toggle_automation" => tool_toggle_automation(rt, ctx, args),
        "jarvis_archive_automation" => tool_archive_automation(rt, args),
        "jarvis_trigger_agent" => tool_trigger_agent(rt, ctx, args).await,
        "jarvis_delete_automation" => tool_delete_automation(rt, ctx, args),
        "jarvis_list_subagents" => tool_list_subagents(rt, args),
        "jarvis_review_traces" => tool_review_traces(rt, args),
        "jarvis_manage_run" => tool_manage_run(rt, ctx, args).await,
        "jarvis_list_pending_gates" => tool_list_pending_gates(rt, args),
        "jarvis_list_mcps" => tool_list_mcps(rt, ctx),
        "jarvis_manage_mcp" => tool_manage_mcp(rt, ctx, args).await,
        "jarvis_delete_mcp" => tool_delete_mcp(rt, ctx, args),
        "jarvis_memory_search" => tool_memory_search(rt, args),
        "jarvis_memory_save" => tool_memory_save(rt, ctx, args),
        "jarvis_memory_delete" => tool_memory_delete(rt, ctx, args),
        "jarvis_kb_overview" => tool_kb_overview(rt, args),
        "jarvis_kb_read" => tool_kb_read(rt, args),
        "jarvis_kb_write" => tool_kb_write(rt, ctx, args),
        "jarvis_kb_ingest" => tool_kb_ingest(rt, ctx, args),
        "jarvis_kb_lint" => tool_kb_lint(rt),
        "jarvis_kb_delete" => tool_kb_delete(rt, ctx, args),
        "jarvis_send_teams_notification" => tool_send_teams_notification(rt, ctx, args).await,
        "jarvis_swarm_create" => tool_swarm_create(rt, ctx, args).await,
        "jarvis_swarm_add_worker" => tool_swarm_add_worker(rt, args).await,
        "jarvis_swarm_post" => tool_swarm_post(rt, args).await,
        "jarvis_swarm_read_board" => tool_swarm_read_board(rt, args),
        "jarvis_swarm_read_worker" => tool_swarm_read_worker(rt, args),
        "jarvis_swarm_update_status" => tool_swarm_update_status(rt, args).await,
        "jarvis_swarm_stop_worker" => tool_swarm_stop_worker(rt, args).await,
        "jarvis_swarm_stop_swarm" => tool_swarm_stop_swarm(rt, args).await,
        "jarvis_swarm_retry_worker" => tool_swarm_retry_worker(rt, args).await,
        "jarvis_swarm_worktree_diff" => tool_swarm_worktree_diff(rt, args),
        "jarvis_swarm_merge_worktree" => tool_swarm_merge_worktree(rt, args).await,
        "jarvis_swarm_set_worker_model" => tool_swarm_set_worker_model(rt, args).await,
        "jarvis_create_tasks" => tool_create_tasks(rt, ctx, args),
        "jarvis_list_tasks" => tool_list_tasks(rt, args),
        "jarvis_update_task" => tool_update_task(rt, ctx, args),
        "jarvis_delete_task" => tool_delete_task(rt, ctx, args),
        "jarvis_emit_event" => tool_emit_event(rt, ctx, args),
        other => Err(anyhow!("unknown Jarvis app tool `{other}`")),
    }
}

// ---------------------------------------------------------------------------
// UI Live Refresh Helper (Ephemeral Bus Event — zero SQLite trace noise)
// ---------------------------------------------------------------------------

fn emit_ui_refresh(rt: &AgentRuntime, ctx: &AppToolContext, topic: &str, payload: Value) {
    rt.bus.publish_ephemeral(BusEvent::new(
        topic,
        EventKind::CustomTopic,
        Some(ctx.agent_id.clone()),
        Some(ctx.thread_id.clone()),
        Some(ctx.run_id.clone()),
        ctx.correlation.clone(),
        payload,
    ));
}

fn is_active_run_status(status: &RunStatus) -> bool {
    matches!(
        status,
        RunStatus::Running
            | RunStatus::WaitingApproval
            | RunStatus::WaitingInput
            | RunStatus::WaitingAuth
    )
}

fn opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn opt_bool(args: &Value, key: &str) -> Option<bool> {
    args.get(key).and_then(|v| v.as_bool())
}

fn opt_usize(args: &Value, key: &str) -> Option<usize> {
    args.get(key).and_then(|v| v.as_u64()).map(|n| n as usize)
}

fn opt_string_vec(args: &Value, key: &str) -> Option<Vec<String>> {
    args.get(key).and_then(|v| v.as_array()).map(|arr| {
        arr.iter()
            .filter_map(|item| item.as_str().map(str::trim).filter(|s| !s.is_empty()))
            .map(|s| s.to_string())
            .collect()
    })
}

fn opt_string_map(args: &Value, key: &str) -> Option<HashMap<String, String>> {
    args.get(key).and_then(|v| v.as_object()).map(|obj| {
        obj.iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
            .collect()
    })
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars).collect();
        format!("{head}…")
    }
}

fn sanitize_agent_id(raw: &str) -> String {
    raw.trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_' || *c == '-')
        .collect()
}

fn slugify_automation_id(input: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in input.trim().to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if (ch == '-' || ch == '_' || ch.is_whitespace()) && !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

fn normalize_permission_mode(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "allow-all" | "allow_all" | "autopilot" => "allow-all".to_string(),
        "assisted" => "assisted".to_string(),
        _ => "manual".to_string(),
    }
}

fn normalize_agent_mode(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "plan" => "plan".to_string(),
        "interactive" => "interactive".to_string(),
        _ => "autopilot".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Group A: System & Providers
// ---------------------------------------------------------------------------

async fn tool_system_status(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolContext,
    args: &Value,
) -> Result<Value> {
    let refresh = opt_bool(args, "refresh_models").unwrap_or(false);
    let providers = rt.providers.status_with_refresh(refresh).await;
    let harness = rt.harness_status().await;
    let browser = rt.browser.status().await;

    let agents = rt.list_agent_summaries();
    let automations = rt.list_automations();
    let enabled_automations = automations.iter().filter(|a| a.enabled).count();
    let threads = rt.db.list_threads().unwrap_or_default();
    let runs = rt.db.list_runs(250).unwrap_or_default();
    let subagents = rt.db.list_subagent_runs(None, 100).unwrap_or_default();
    let pending_approvals = rt.db.count_pending_approvals().unwrap_or(0);
    let pending_clarifications = rt
        .db
        .list_clarifications(true)
        .map(|c| c.len())
        .unwrap_or(0);
    let mcps = rt.mcp_servers_snapshot();
    let enabled_mcps = mcps.iter().filter(|m| m.enabled).count();
    let kb_stats = rt.kb.overview().ok().map(|o| o.stats);
    let atomic_memories = rt.db.count_memories().unwrap_or(0);

    let active_runs: Vec<_> = runs.iter().filter(|r| is_active_run_status(&r.status)).collect();
    let running_subagents = subagents.iter().filter(|s| s.status == "running").count();

    let total_runs = runs.len();
    let completed_runs = runs
        .iter()
        .filter(|r| r.status == RunStatus::Completed)
        .count();
    let failed_runs = runs.iter().filter(|r| r.status == RunStatus::Failed).count();

    let approvals_all = rt.db.list_approvals(false).unwrap_or_default();
    let approved_count = approvals_all
        .iter()
        .filter(|a| a.status == ApprovalStatus::Approved)
        .count();
    let decided_approvals = approvals_all
        .iter()
        .filter(|a| matches!(a.status, ApprovalStatus::Approved | ApprovalStatus::Rejected))
        .count();
    let approval_rate_pct = if decided_approvals > 0 {
        Some(((approved_count as f64 / decided_approvals as f64) * 1000.0).round() / 10.0)
    } else {
        None
    };

    let notif_cfg = rt.notifications_config();
    let teams_webhook_env = notif_cfg.teams_webhook_url_env.trim();
    let teams_webhook_configured =
        !teams_webhook_env.is_empty() && rt.secrets.is_configured(teams_webhook_env);

    Ok(json!({
        "daemon": {
            "status": "ok",
            "version": env!("CARGO_PKG_VERSION"),
            "bind_addr": rt.cfg.daemon.bind_addr,
            "uptime_secs": rt.started_at.elapsed().as_secs(),
            "default_working_directory": rt.default_working_directory,
        },
        "current_context": {
            "thread_id": ctx.thread_id,
            "agent_id": ctx.agent_id,
            "run_id": ctx.run_id,
        },
        "harness": {
            "active_harness": harness.active_harness,
            "capabilities": harness.capabilities,
        },
        "providers": providers,
        "counts": {
            "total_agents": agents.len(),
            "total_automations": automations.len(),
            "enabled_automations": enabled_automations,
            "total_threads": threads.len(),
            "active_runs": active_runs.len(),
            "running_subagents": running_subagents,
            "pending_approvals": pending_approvals,
            "pending_clarifications": pending_clarifications,
            "total_mcps": mcps.len(),
            "enabled_mcps": enabled_mcps,
            "atomic_memories": atomic_memories,
        },
        "metrics": {
            "recent_runs_sampled": total_runs,
            "completed": completed_runs,
            "failed": failed_runs,
            "approval_rate_pct": approval_rate_pct,
        },
        "knowledge_base": kb_stats,
        "browser": {
            "running": browser.running,
            "tabs_count": browser.tabs.len(),
            "cdp_endpoint": browser.cdp_endpoint,
        },
        "notifications": {
            "enabled": notif_cfg.enabled,
            "teams_webhook_env": notif_cfg.teams_webhook_url_env,
            "teams_webhook_configured": teams_webhook_configured,
        },
        "summary": format!(
            "{} agents ({} automations enabled), {} active runs, {} running subagents, {} pending approvals",
            agents.len(),
            enabled_automations,
            active_runs.len(),
            running_subagents,
            pending_approvals
        ),
    }))
}

fn tool_select_provider(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolContext,
    args: &Value,
) -> Result<Value> {
    let provider = opt_str(args, "provider")
        .ok_or_else(|| anyhow!("`provider` is required"))?;
    let model = opt_str(args, "model").map(|s| s.to_string());
    let status = rt.providers.set_active(provider, model.clone())?;
    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.provider_updated",
        json!({ "provider": status.active_provider, "model": status.active_model }),
    );
    Ok(json!({
        "updated": true,
        "active_provider": status.active_provider,
        "active_model": status.active_model,
        "active_label": status.active_label,
        "summary": format!("Switched provider to {}", status.active_label),
    }))
}

// ---------------------------------------------------------------------------
// Group B: Threads & Sessions
// ---------------------------------------------------------------------------

fn tool_list_threads(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolContext,
    args: &Value,
) -> Result<Value> {
    let active_only = opt_bool(args, "active_only").unwrap_or(false);
    let agent_filter = opt_str(args, "agent_id");
    let limit = opt_usize(args, "limit").unwrap_or(30).clamp(1, 100);

    let threads = rt.db.list_threads()?;
    let runs = rt.db.list_runs(300).unwrap_or_default();
    let msg_counts = rt.db.count_messages_by_thread().unwrap_or_default();

    let mut active_run_by_thread: HashMap<String, &RunRecord> = HashMap::new();
    let mut last_run_by_thread: HashMap<String, &RunRecord> = HashMap::new();
    for run in &runs {
        last_run_by_thread.entry(run.thread_id.clone()).or_insert(run);
        if is_active_run_status(&run.status) {
            active_run_by_thread
                .entry(run.thread_id.clone())
                .or_insert(run);
        }
    }

    let mut items = Vec::new();
    let mut active_other_count = 0usize;

    for t in threads {
        if let Some(af) = agent_filter {
            if t.agent_id != af {
                continue;
            }
        }
        let is_current = t.id == ctx.thread_id;
        let active_run = active_run_by_thread.get(&t.id).copied();
        let is_active = active_run.is_some();
        if is_active && !is_current {
            active_other_count += 1;
        }
        if active_only && !is_active {
            continue;
        }
        let last_run = last_run_by_thread.get(&t.id).copied();
        items.push(json!({
            "id": t.id,
            "title": t.title,
            "agent_id": t.agent_id,
            "is_current_thread": is_current,
            "is_active": is_active,
            "message_count": msg_counts.get(&t.id).copied().unwrap_or(0),
            "working_directory": t.working_directory,
            "permission_mode": t.permission_mode,
            "agent_mode": t.agent_mode,
            "enabled_mcp_servers": t.enabled_mcp_servers,
            "model": t.model,
            "updated_at": t.updated_at,
            "active_run": active_run.map(|r| json!({
                "id": r.id,
                "status": r.status.as_str(),
                "steps_taken": r.steps_taken,
                "trigger_source": r.trigger_source,
                "started_at": r.started_at,
            })),
            "last_run": last_run.map(|r| json!({
                "id": r.id,
                "status": r.status.as_str(),
                "steps_taken": r.steps_taken,
                "error": r.error,
                "started_at": r.started_at,
                "finished_at": r.finished_at,
            })),
        }));
        if items.len() >= limit {
            break;
        }
    }

    Ok(json!({
        "current_thread_id": ctx.thread_id,
        "returned_count": items.len(),
        "other_active_threads_count": active_other_count,
        "threads": items,
        "summary": format!(
            "{} threads ({} other active)",
            items.len(),
            active_other_count
        ),
    }))
}

fn tool_get_thread_messages(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let thread_id = opt_str(args, "thread_id")
        .ok_or_else(|| anyhow!("`thread_id` is required"))?;
    let limit = opt_usize(args, "limit").unwrap_or(25).clamp(1, 100);
    let thread = rt
        .db
        .get_thread(thread_id)?
        .ok_or_else(|| anyhow!("thread `{thread_id}` not found"))?;
    let all_msgs = rt.db.list_messages(thread_id, 200)?;
    let total = all_msgs.len();
    let skip = total.saturating_sub(limit);
    let redact = rt.cfg.security.redact_secrets_in_logs;
    let messages: Vec<Value> = all_msgs
        .into_iter()
        .skip(skip)
        .map(|m| {
            let content = if redact {
                crate::redact::redact_str(&m.content)
            } else {
                m.content
            };
            json!({
                "id": m.id,
                "role": m.role,
                "tool_name": m.tool_name,
                "content": truncate_str(&content, 2000),
                "created_at": m.created_at,
            })
        })
        .collect();

    Ok(json!({
        "thread": {
            "id": thread.id,
            "title": thread.title,
            "agent_id": thread.agent_id,
            "working_directory": thread.working_directory,
            "permission_mode": thread.permission_mode,
            "agent_mode": thread.agent_mode,
            "enabled_mcp_servers": thread.enabled_mcp_servers,
            "model": thread.model,
        },
        "total_messages": total,
        "messages": messages,
        "summary": format!("Read {} of {} messages from `{}`", messages.len(), total, thread.title),
    }))
}

async fn tool_manage_thread(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolContext,
    args: &Value,
) -> Result<Value> {
    let action = opt_str(args, "action")
        .ok_or_else(|| anyhow!("`action` is required"))?;

    match action {
        "create" => {
            let agent_id = opt_str(args, "agent_id").unwrap_or("jarvis");
            let _ = rt.get_agent(agent_id)?;
            let title = opt_str(args, "title")
                .map(|s| s.to_string())
                .unwrap_or_else(|| "New thread".to_string());
            let opts = CreateThreadOptions {
                harness: None,
                working_directory: opt_str(args, "working_directory").map(|s| s.to_string()),
                permission_mode: opt_str(args, "permission_mode").map(normalize_permission_mode),
                agent_mode: opt_str(args, "agent_mode").map(normalize_agent_mode),
                enabled_mcp_servers: opt_string_vec(args, "enabled_mcp_servers"),
                model: opt_str(args, "model").map(|s| s.to_string()),
            };
            let default_mcp = rt.default_enabled_mcp_names();
            let thread = rt.db.create_thread_with_options(
                agent_id,
                &title,
                opts,
                Some(&rt.default_working_directory),
                &default_mcp,
            )?;
            emit_ui_refresh(
                rt,
                ctx,
                "control_plane.thread_created",
                json!({ "thread_id": thread.id, "title": thread.title }),
            );
            Ok(json!({
                "action": "create",
                "thread": thread,
                "summary": format!("Created thread `{}`", title),
            }))
        }
        "update" => {
            let thread_id = opt_str(args, "thread_id").unwrap_or(&ctx.thread_id);
            let patch = UpdateThreadRequest {
                title: opt_str(args, "title").map(|s| s.to_string()),
                working_directory: opt_str(args, "working_directory").map(|s| s.to_string()),
                permission_mode: opt_str(args, "permission_mode").map(normalize_permission_mode),
                agent_mode: opt_str(args, "agent_mode").map(normalize_agent_mode),
                enabled_mcp_servers: opt_string_vec(args, "enabled_mcp_servers"),
                model: opt_str(args, "model").map(|s| s.to_string()),
            };
            let mode_changed = patch.permission_mode.is_some() || patch.agent_mode.is_some();
            let updated = rt
                .db
                .update_thread(thread_id, &patch)?
                .ok_or_else(|| anyhow!("thread `{thread_id}` not found"))?;
            if mode_changed {
                if let Some(sid) = updated.harness_session_id.as_deref() {
                    let _ = rt
                        .harness
                        .configure_session(
                            sid,
                            Some(&updated.permission_mode),
                            Some(&updated.agent_mode),
                        )
                        .await;
                }
            }
            emit_ui_refresh(
                rt,
                ctx,
                "control_plane.thread_updated",
                json!({ "thread_id": updated.id }),
            );
            Ok(json!({
                "action": "update",
                "thread": updated,
                "summary": format!("Updated thread `{}`", updated.title),
            }))
        }
        "send_message" => {
            let thread_id = opt_str(args, "thread_id")
                .ok_or_else(|| anyhow!("`thread_id` is required for action='send_message'"))?;
            if thread_id == ctx.thread_id {
                return Err(anyhow!(
                    "cannot recursively send_message to the currently executing thread"
                ));
            }
            let message = opt_str(args, "message")
                .ok_or_else(|| anyhow!("`message` is required for action='send_message'"))?;
            let dry_run = opt_bool(args, "dry_run").unwrap_or(false);
            let run = rt
                .handle_user_reply_with_correlation(
                    thread_id,
                    message,
                    dry_run,
                    Vec::new(),
                    ctx.correlation.next_hop(&ctx.run_id),
                )
                .await?;
            Ok(json!({
                "action": "send_message",
                "thread_id": thread_id,
                "run": run,
                "summary": format!("Posted message to thread `{thread_id}` (run `{}`)", run.id),
            }))
        }
        "cancel" => {
            let thread_id = opt_str(args, "thread_id")
                .ok_or_else(|| anyhow!("`thread_id` is required for action='cancel'"))?;
            let reason = opt_str(args, "reason").map(|s| s.to_string());
            let canceled = rt.cancel_thread_runs(thread_id, reason);
            emit_ui_refresh(
                rt,
                ctx,
                "control_plane.thread_canceled",
                json!({ "thread_id": thread_id, "canceled_run_ids": canceled }),
            );
            Ok(json!({
                "action": "cancel",
                "thread_id": thread_id,
                "canceled_run_ids": canceled,
                "summary": format!("Canceled {} active run(s) on thread `{thread_id}`", canceled.len()),
            }))
        }
        other => Err(anyhow!("unsupported thread action `{other}`")),
    }
}

async fn tool_delete_thread(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolContext,
    args: &Value,
) -> Result<Value> {
    let thread_id = opt_str(args, "thread_id")
        .ok_or_else(|| anyhow!("`thread_id` is required"))?;
    if thread_id == ctx.thread_id {
        return Err(anyhow!("cannot delete the currently active thread"));
    }
    let deleted = rt
        .delete_thread(thread_id)
        .await?
        .ok_or_else(|| anyhow!("thread `{thread_id}` not found"))?;
    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.thread_deleted",
        json!({ "thread_id": deleted.id }),
    );
    Ok(json!({
        "deleted": true,
        "id": deleted.id,
        "title": deleted.title,
        "summary": format!("Deleted thread `{}`", deleted.title),
    }))
}

// ---------------------------------------------------------------------------
// Group C: Agents & Automations
// ---------------------------------------------------------------------------

fn tool_list_agents(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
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

fn tool_get_automation(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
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

fn tool_upsert_automation(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolContext,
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
        .ok_or_else(|| anyhow!("`instructions` (runbook/prompt) is required when creating a new automation"))?;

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

fn tool_toggle_automation(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolContext,
    args: &Value,
) -> Result<Value> {
    let raw_id = opt_str(args, "id").ok_or_else(|| anyhow!("`id` is required"))?;
    let id = sanitize_agent_id(raw_id);
    if id.is_empty() || id == "jarvis" {
        return Err(anyhow!("invalid automation id `{raw_id}`"));
    }
    let enabled = opt_bool(args, "enabled").ok_or_else(|| anyhow!("`enabled` boolean is required"))?;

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

fn tool_archive_automation(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let raw_id = opt_str(args, "agent_id")
        .or_else(|| opt_str(args, "id"))
        .ok_or_else(|| anyhow!("`agent_id` is required"))?;
    let id = sanitize_agent_id(raw_id);
    if id.is_empty() || id == "jarvis" {
        return Err(anyhow!("invalid automation id `{raw_id}`"));
    }
    let archived = opt_bool(args, "archived")
        .ok_or_else(|| anyhow!("`archived` boolean is required"))?;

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

async fn tool_trigger_agent(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolContext,
    args: &Value,
) -> Result<Value> {
    let agent_id = opt_str(args, "agent_id")
        .ok_or_else(|| anyhow!("`agent_id` is required"))?;
    if agent_id == "jarvis" && opt_str(args, "thread_id") == Some(ctx.thread_id.as_str()) {
        return Err(anyhow!("cannot trigger `jarvis` recursively on the current thread"));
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

fn tool_delete_automation(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolContext,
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
// Group D: Subagents, Traces, Runs & Pending Gates
// ---------------------------------------------------------------------------

fn tool_list_subagents(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    if let Some(sub_id) = opt_str(args, "subagent_id") {
        let rec = rt
            .db
            .get_subagent_run(sub_id)?
            .ok_or_else(|| anyhow!("subagent `{sub_id}` not found"))?;
        let tool_calls: Vec<Value> = rec
            .tool_calls
            .iter()
            .map(|tc| {
                json!({
                    "tool_call_id": tc.tool_call_id,
                    "tool_name": tc.tool_name,
                    "status": tc.status,
                    "result_preview": tc.result_preview.as_deref().map(|s| truncate_str(s, 500)),
                    "error": tc.error,
                    "started_at": tc.started_at,
                    "finished_at": tc.finished_at,
                })
            })
            .collect();
        return Ok(json!({
            "subagent": {
                "id": rec.id,
                "subagent_id": rec.subagent_id,
                "run_id": rec.run_id,
                "thread_id": rec.thread_id,
                "name": rec.name,
                "display_name": rec.display_name,
                "agent_type": rec.agent_type,
                "execution_mode": rec.execution_mode,
                "model": rec.model,
                "description": rec.description,
                "prompt": rec.prompt.as_deref().map(|s| truncate_str(s, 2000)),
                "status": rec.status,
                "total_tool_calls": rec.total_tool_calls,
                "total_tokens": rec.total_tokens,
                "duration_ms": rec.duration_ms,
                "error": rec.error,
                "output_text": rec.output_text.as_deref().map(|s| truncate_str(s, 3000)),
                "tool_calls": tool_calls,
                "started_at": rec.started_at,
                "finished_at": rec.finished_at,
            },
            "summary": format!("Subagent `{}` ({})", rec.display_name, rec.status),
        }));
    }

    let status_filter = opt_str(args, "status");
    let thread_filter = opt_str(args, "thread_id");
    let run_filter = opt_str(args, "run_id");
    let limit = opt_usize(args, "limit").unwrap_or(30).clamp(1, 100);

    let all = rt.db.list_subagent_runs(thread_filter, 120)?;
    let thread_titles = rt.db.list_thread_titles_map().unwrap_or_default();
    let mut running_count = 0usize;
    let mut items = Vec::new();
    for s in all {
        if s.status == "running" {
            running_count += 1;
        }
        if let Some(st) = status_filter {
            if !s.status.eq_ignore_ascii_case(st) {
                continue;
            }
        }
        if let Some(rid) = run_filter {
            if s.run_id != rid {
                continue;
            }
        }
        items.push(json!({
            "id": s.id,
            "subagent_id": s.subagent_id,
            "display_name": s.display_name,
            "name": s.name,
            "agent_type": s.agent_type,
            "status": s.status,
            "model": s.model,
            "thread_id": s.thread_id,
            "thread_title": thread_titles.get(&s.thread_id),
            "run_id": s.run_id,
            "description": s.description,
            "total_tool_calls": s.total_tool_calls,
            "total_tokens": s.total_tokens,
            "duration_ms": s.duration_ms,
            "error": s.error,
            "started_at": s.started_at,
            "finished_at": s.finished_at,
        }));
        if items.len() >= limit {
            break;
        }
    }

    // Also include active top-level specialist/automation runs for complete visibility
    let active_agent_runs: Vec<Value> = rt
        .db
        .list_runs(100)
        .unwrap_or_default()
        .into_iter()
        .filter(|r| is_active_run_status(&r.status))
        .map(|r| {
            json!({
                "run_id": r.id,
                "agent_id": r.agent_id,
                "thread_id": r.thread_id,
                "thread_title": thread_titles.get(&r.thread_id),
                "status": r.status.as_str(),
                "trigger_source": r.trigger_source,
                "steps_taken": r.steps_taken,
                "started_at": r.started_at,
            })
        })
        .collect();

    Ok(json!({
        "running_subagents_count": running_count,
        "returned_subagents": items.len(),
        "subagents": items,
        "active_agent_runs_count": active_agent_runs.len(),
        "active_agent_runs": active_agent_runs,
        "summary": format!(
            "{} running subagent(s), {} active agent run(s)",
            running_count,
            active_agent_runs.len()
        ),
    }))
}

fn tool_review_traces(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    if let Some(run_id) = opt_str(args, "run_id") {
        let bundle = rt
            .build_run_audit_bundle(run_id)?
            .ok_or_else(|| anyhow!("run `{run_id}` not found"))?;
        let messages: Vec<Value> = bundle
            .messages
            .into_iter()
            .rev()
            .take(40)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|m| {
                json!({
                    "role": m.role,
                    "tool_name": m.tool_name,
                    "content": truncate_str(&m.content, 1200),
                    "created_at": m.created_at,
                })
            })
            .collect();
        let events: Vec<Value> = bundle
            .events
            .into_iter()
            .take(80)
            .map(|e| {
                json!({
                    "topic": e.topic,
                    "kind": e.kind,
                    "created_at": e.created_at,
                    "payload": truncate_str(&e.payload.to_string(), 400),
                })
            })
            .collect();
        return Ok(json!({
            "run": bundle.run,
            "thread": bundle.thread.map(|t| json!({
                "id": t.id,
                "title": t.title,
                "agent_id": t.agent_id,
                "working_directory": t.working_directory,
                "permission_mode": t.permission_mode,
                "agent_mode": t.agent_mode,
            })),
            "approvals": bundle.approvals,
            "clarifications": bundle.clarifications,
            "subagents": bundle.subagents.into_iter().map(|s| json!({
                "id": s.id,
                "display_name": s.display_name,
                "status": s.status,
                "total_tool_calls": s.total_tool_calls,
                "duration_ms": s.duration_ms,
                "error": s.error,
            })).collect::<Vec<_>>(),
            "messages": messages,
            "events": events,
            "summary": format!("Audited run `{run_id}` ({})", bundle.run.status.as_str()),
        }));
    }

    let status_filter = opt_str(args, "status");
    let agent_filter = opt_str(args, "agent_id");
    let thread_filter = opt_str(args, "thread_id");
    let limit = opt_usize(args, "limit").unwrap_or(15).clamp(1, 50);

    let runs = rt.db.list_runs(150).unwrap_or_default();
    let events = rt.db.list_events(300).unwrap_or_default();
    let thread_titles = rt.db.list_thread_titles_map().unwrap_or_default();
    let agent_names: HashMap<String, String> = rt
        .list_agent_summaries()
        .into_iter()
        .map(|a| (a.id, a.name))
        .collect();

    let mut run_to_corr: HashMap<String, String> = HashMap::new();
    let mut grouped: HashMap<String, (Vec<RunRecord>, Vec<BusEvent>)> = HashMap::new();
    for run in runs {
        run_to_corr.insert(run.id.clone(), run.correlation_id.clone());
        grouped
            .entry(run.correlation_id.clone())
            .or_insert_with(|| (Vec::new(), Vec::new()))
            .0
            .push(run);
    }
    for ev in events {
        let target_corr = ev
            .run_id
            .as_deref()
            .and_then(|rid| run_to_corr.get(rid))
            .cloned()
            .unwrap_or_else(|| ev.correlation.correlation_id.clone());
        grouped
            .entry(target_corr)
            .or_insert_with(|| (Vec::new(), Vec::new()))
            .1
            .push(ev);
    }

    let mut traces: Vec<(String, Value)> = Vec::new();
    for (corr_id, (mut c_runs, mut c_events)) in grouped {
        c_runs.sort_by_key(|r| r.started_at);
        c_events.sort_by_key(|e| e.created_at);

        let agent_id = c_runs
            .first()
            .map(|r| r.agent_id.clone())
            .or_else(|| c_events.iter().find_map(|e| e.agent_id.clone()))
            .unwrap_or_else(|| "system".to_string());
        let thread_id = c_runs
            .first()
            .map(|r| r.thread_id.clone())
            .or_else(|| c_events.iter().find_map(|e| e.thread_id.clone()));

        if let Some(af) = agent_filter {
            if agent_id != af {
                continue;
            }
        }
        if let Some(tf) = thread_filter {
            if thread_id.as_deref() != Some(tf) {
                continue;
            }
        }

        let status = if c_runs.iter().any(|r| r.status == RunStatus::Failed) {
            "failed"
        } else if c_runs.iter().any(|r| r.status == RunStatus::Running) {
            "running"
        } else if c_runs.iter().any(|r| r.status == RunStatus::WaitingApproval) {
            "waiting_approval"
        } else if c_runs.iter().any(|r| r.status == RunStatus::WaitingInput) {
            "waiting_input"
        } else if c_runs.iter().any(|r| r.status == RunStatus::WaitingAuth) {
            "waiting_auth"
        } else if c_runs.iter().any(|r| r.status == RunStatus::Canceled) {
            "canceled"
        } else {
            "completed"
        };

        if let Some(sf) = status_filter {
            if !status.eq_ignore_ascii_case(sf) {
                continue;
            }
        }

        let started_at = c_runs
            .first()
            .map(|r| r.started_at)
            .into_iter()
            .chain(c_events.first().map(|e| e.created_at))
            .min()
            .map(|dt| dt.to_rfc3339())
            .unwrap_or_default();

        let duration_ms = if !c_runs.is_empty() {
            let start = c_runs.iter().map(|r| r.started_at).min();
            let end = c_runs.iter().filter_map(|r| r.finished_at).max();
            match (start, end) {
                (Some(s), Some(e)) => Some((e - s).num_milliseconds().max(0) as u64),
                _ => None,
            }
        } else {
            None
        };

        let agent_name = agent_names
            .get(&agent_id)
            .cloned()
            .unwrap_or_else(|| agent_id.clone());
        let title = thread_id
            .as_deref()
            .and_then(|tid| thread_titles.get(tid).cloned())
            .unwrap_or_else(|| format!("{agent_name} trace"));

        let tool_calls: Vec<String> = c_events
            .iter()
            .filter(|e| matches!(e.kind, EventKind::ToolCallStarted))
            .filter_map(|e| {
                e.payload
                    .get("tool_name")
                    .or_else(|| e.payload.get("tool"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            })
            .take(25)
            .collect();

        let run_summaries: Vec<Value> = c_runs
            .iter()
            .map(|r| {
                json!({
                    "run_id": r.id,
                    "agent_id": r.agent_id,
                    "status": r.status.as_str(),
                    "trigger_source": r.trigger_source,
                    "steps_taken": r.steps_taken,
                    "dry_run": r.dry_run,
                    "error": r.error,
                    "started_at": r.started_at,
                    "finished_at": r.finished_at,
                })
            })
            .collect();

        traces.push((
            started_at.clone(),
            json!({
                "correlation_id": corr_id,
                "title": title,
                "agent_id": agent_id,
                "agent_name": agent_name,
                "thread_id": thread_id,
                "status": status,
                "started_at": started_at,
                "duration_ms": duration_ms,
                "run_count": run_summaries.len(),
                "event_count": c_events.len(),
                "tools_used": tool_calls,
                "runs": run_summaries,
            }),
        ));
    }

    traces.sort_by(|a, b| b.0.cmp(&a.0));
    let out: Vec<Value> = traces.into_iter().take(limit).map(|(_, v)| v).collect();

    Ok(json!({
        "returned_count": out.len(),
        "traces": out,
        "summary": format!("Reviewed {} workflow trace(s)", out.len()),
    }))
}

async fn tool_manage_run(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolContext,
    args: &Value,
) -> Result<Value> {
    let action = opt_str(args, "action").ok_or_else(|| anyhow!("`action` is required"))?;
    match action {
        "cancel" => {
            let run_id = opt_str(args, "run_id")
                .ok_or_else(|| anyhow!("`run_id` is required for cancel"))?;
            let reason = opt_str(args, "reason").map(|s| s.to_string());
            let canceled = rt.cancel_run(run_id, reason);
            emit_ui_refresh(
                rt,
                ctx,
                "control_plane.run_canceled",
                json!({ "run_id": run_id, "canceled_run_ids": canceled }),
            );
            Ok(json!({
                "action": "cancel",
                "run_id": run_id,
                "canceled_run_ids": canceled,
                "summary": format!("Canceled run `{run_id}`"),
            }))
        }
        "replay" => {
            let run_id = opt_str(args, "run_id")
                .ok_or_else(|| anyhow!("`run_id` is required for replay"))?;
            let dry_run = opt_bool(args, "dry_run").unwrap_or(true);
            let replayed = rt.replay_run(run_id, dry_run).await?;
            Ok(json!({
                "action": "replay",
                "source_run_id": run_id,
                "dry_run": dry_run,
                "replayed_run": replayed,
                "summary": format!("Replayed run `{run_id}` (new run `{}`)", replayed.id),
            }))
        }
        "cleanup_orphaned_traces" => {
            let deleted = rt.db.cleanup_orphaned_events()?;
            emit_ui_refresh(
                rt,
                ctx,
                "control_plane.traces_cleaned",
                json!({ "deleted_events": deleted }),
            );
            Ok(json!({
                "action": "cleanup_orphaned_traces",
                "deleted_events": deleted,
                "summary": format!("Cleaned up {deleted} orphaned trace event(s)"),
            }))
        }
        other => Err(anyhow!("unsupported run action `{other}`")),
    }
}

fn tool_list_pending_gates(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let pending_only = opt_bool(args, "pending_only").unwrap_or(true);
    let limit = opt_usize(args, "limit").unwrap_or(30).clamp(1, 100);
    let thread_titles = rt.db.list_thread_titles_map().unwrap_or_default();

    let approvals: Vec<Value> = rt
        .db
        .list_approvals(pending_only)?
        .into_iter()
        .take(limit)
        .map(|a| {
            json!({
                "id": a.id,
                "run_id": a.run_id,
                "thread_id": a.thread_id,
                "thread_title": thread_titles.get(&a.thread_id),
                "agent_id": a.agent_id,
                "tool_name": a.tool_name,
                "reason": a.reason,
                "status": a.status.as_str(),
                "created_at": a.created_at,
                "decided_at": a.decided_at,
            })
        })
        .collect();

    let clarifications: Vec<Value> = rt
        .db
        .list_clarifications(pending_only)?
        .into_iter()
        .take(limit)
        .map(|c| {
            json!({
                "id": c.id,
                "run_id": c.run_id,
                "thread_id": c.thread_id,
                "thread_title": thread_titles.get(&c.thread_id),
                "agent_id": c.agent_id,
                "agent_name": c.agent_name,
                "question": c.question,
                "options": c.options,
                "status": c.status,
                "answer": c.answer,
                "created_at": c.created_at,
            })
        })
        .collect();

    Ok(json!({
        "pending_only": pending_only,
        "approvals_count": approvals.len(),
        "clarifications_count": clarifications.len(),
        "approvals": approvals,
        "clarifications": clarifications,
        "summary": format!(
            "{} approval(s), {} clarification(s)",
            approvals.len(),
            clarifications.len()
        ),
    }))
}

// ---------------------------------------------------------------------------
// Group E: MCP Servers / Integrations
// ---------------------------------------------------------------------------

fn redact_mcp_api_json(mut val: Value, enabled_on_thread: bool) -> Value {
    if let Some(obj) = val.as_object_mut() {
        // Never leak raw env or header secret values to the LLM; keep keys / `${env:...}` placeholders only
        if let Some(env_map) = obj.get("env").and_then(|v| v.as_object()).cloned() {
            let safe_env: serde_json::Map<String, Value> = env_map
                .into_iter()
                .map(|(k, v)| {
                    let s = v.as_str().unwrap_or("");
                    let safe = if s.starts_with("${env:") && s.ends_with('}') {
                        s.to_string()
                    } else if s.is_empty() {
                        String::new()
                    } else {
                        "[REDACTED]".to_string()
                    };
                    (k, Value::String(safe))
                })
                .collect();
            obj.insert("env".to_string(), Value::Object(safe_env));
        }
        if let Some(hdr_map) = obj.get("headers").and_then(|v| v.as_object()).cloned() {
            let safe_hdr: serde_json::Map<String, Value> = hdr_map
                .into_iter()
                .map(|(k, v)| {
                    let s = v.as_str().unwrap_or("");
                    let safe = if s.contains("${env:") {
                        s.to_string()
                    } else {
                        "[REDACTED]".to_string()
                    };
                    (k, Value::String(safe))
                })
                .collect();
            obj.insert("headers".to_string(), Value::Object(safe_hdr));
        }
        obj.insert(
            "enabled_on_current_thread".to_string(),
            Value::Bool(enabled_on_thread),
        );
    }
    val
}

fn tool_list_mcps(rt: &Arc<AgentRuntime>, ctx: &AppToolContext) -> Result<Value> {
    let thread_mcps = rt
        .db
        .get_thread(&ctx.thread_id)
        .ok()
        .flatten()
        .map(|t| t.enabled_mcp_servers)
        .unwrap_or_default();

    let list = rt.mcp_store.list();
    let enabled_count = list.iter().filter(|s| s.enabled).count();
    let servers: Vec<Value> = list
        .iter()
        .map(|srv| {
            let on_thread = thread_mcps.iter().any(|n| n == &srv.name);
            redact_mcp_api_json(rt.mcp_store.server_to_api_json(srv), on_thread)
        })
        .collect();

    Ok(json!({
        "config_path": rt.mcp_store.config_path_display(),
        "total_servers": servers.len(),
        "enabled_servers": enabled_count,
        "current_thread_mcps": thread_mcps,
        "servers": servers,
        "summary": format!("{} MCP server(s) ({} enabled)", servers.len(), enabled_count),
    }))
}

fn sync_mcp_on_thread(rt: &AgentRuntime, thread_id: &str, name: &str, attach: bool) -> Result<Vec<String>> {
    let Some(thread) = rt.db.get_thread(thread_id)? else {
        return Ok(Vec::new());
    };
    let mut mcps = thread.enabled_mcp_servers;
    if attach {
        if !mcps.iter().any(|m| m == name) {
            mcps.push(name.to_string());
        }
    } else {
        mcps.retain(|m| m != name);
    }
    let patch = UpdateThreadRequest {
        enabled_mcp_servers: Some(mcps.clone()),
        ..UpdateThreadRequest::default()
    };
    let _ = rt.db.update_thread(thread_id, &patch)?;
    Ok(mcps)
}

async fn tool_manage_mcp(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolContext,
    args: &Value,
) -> Result<Value> {
    let action = opt_str(args, "action").ok_or_else(|| anyhow!("`action` is required"))?;
    let name = opt_str(args, "name").ok_or_else(|| anyhow!("`name` is required"))?;
    let apply_thread = opt_bool(args, "apply_to_current_thread").unwrap_or(false);

    match action {
        "add" => {
            let cfg = McpServerConfig {
                name: name.to_string(),
                transport_type: opt_str(args, "transport_type").map(|s| s.to_string()),
                command: opt_str(args, "command").unwrap_or_default().to_string(),
                args: opt_string_vec(args, "args").unwrap_or_default(),
                url: opt_str(args, "url").map(|s| s.to_string()),
                headers: opt_string_map(args, "headers").unwrap_or_default(),
                env: opt_string_map(args, "env").unwrap_or_default(),
                cwd: opt_str(args, "cwd").map(|s| s.to_string()),
                tools: opt_string_vec(args, "tools").unwrap_or_default(),
                timeout_ms: args.get("timeout_ms").and_then(|v| v.as_u64()),
                description: opt_str(args, "description").map(|s| s.to_string()),
                category: opt_str(args, "category").map(|s| s.to_string()),
                enabled: opt_bool(args, "enabled").unwrap_or(true),
            };
            let added = rt.mcp_store.add_server(cfg)?;
            let mut thread_mcps = None;
            if apply_thread {
                thread_mcps = Some(sync_mcp_on_thread(rt, &ctx.thread_id, &added.name, added.enabled)?);
            }
            emit_ui_refresh(
                rt,
                ctx,
                "control_plane.mcp_updated",
                json!({ "action": "add", "name": added.name }),
            );
            Ok(json!({
                "action": "add",
                "server": redact_mcp_api_json(rt.mcp_store.server_to_api_json(&added), apply_thread && added.enabled),
                "current_thread_mcps": thread_mcps,
                "summary": format!("Added MCP server `{}`", added.name),
            }))
        }
        "update" => {
            let existing = rt
                .mcp_store
                .get(name)
                .ok_or_else(|| anyhow!("MCP server `{name}` not found"))?;
            let cfg = McpServerConfig {
                name: existing.name.clone(),
                transport_type: opt_str(args, "transport_type")
                    .map(|s| s.to_string())
                    .or(existing.transport_type),
                command: opt_str(args, "command")
                    .map(|s| s.to_string())
                    .unwrap_or(existing.command),
                args: opt_string_vec(args, "args").unwrap_or(existing.args),
                url: if args.get("url").is_some() {
                    opt_str(args, "url").map(|s| s.to_string())
                } else {
                    existing.url
                },
                headers: opt_string_map(args, "headers").unwrap_or(existing.headers),
                env: opt_string_map(args, "env").unwrap_or(existing.env),
                cwd: if args.get("cwd").is_some() {
                    opt_str(args, "cwd").map(|s| s.to_string())
                } else {
                    existing.cwd
                },
                tools: opt_string_vec(args, "tools").unwrap_or(existing.tools),
                timeout_ms: args
                    .get("timeout_ms")
                    .and_then(|v| v.as_u64())
                    .or(existing.timeout_ms),
                description: if args.get("description").is_some() {
                    opt_str(args, "description").map(|s| s.to_string())
                } else {
                    existing.description
                },
                category: if args.get("category").is_some() {
                    opt_str(args, "category").map(|s| s.to_string())
                } else {
                    existing.category
                },
                enabled: opt_bool(args, "enabled").unwrap_or(existing.enabled),
            };
            let updated = rt.mcp_store.update_server(name, cfg)?;
            let mut thread_mcps = None;
            if apply_thread {
                thread_mcps = Some(sync_mcp_on_thread(
                    rt,
                    &ctx.thread_id,
                    &updated.name,
                    updated.enabled,
                )?);
            }
            emit_ui_refresh(
                rt,
                ctx,
                "control_plane.mcp_updated",
                json!({ "action": "update", "name": updated.name }),
            );
            Ok(json!({
                "action": "update",
                "server": redact_mcp_api_json(rt.mcp_store.server_to_api_json(&updated), apply_thread && updated.enabled),
                "current_thread_mcps": thread_mcps,
                "summary": format!("Updated MCP server `{}`", updated.name),
            }))
        }
        "toggle" => {
            let enabled =
                opt_bool(args, "enabled").ok_or_else(|| anyhow!("`enabled` boolean is required for toggle"))?;
            let updated = rt
                .toggle_mcp_server(name, enabled)?
                .ok_or_else(|| anyhow!("MCP server `{name}` not found"))?;
            let mut thread_mcps = None;
            if apply_thread {
                thread_mcps = Some(sync_mcp_on_thread(
                    rt,
                    &ctx.thread_id,
                    &updated.name,
                    enabled,
                )?);
            }
            emit_ui_refresh(
                rt,
                ctx,
                "control_plane.mcp_updated",
                json!({ "action": "toggle", "name": updated.name, "enabled": enabled }),
            );
            Ok(json!({
                "action": "toggle",
                "server": redact_mcp_api_json(rt.mcp_store.server_to_api_json(&updated), apply_thread && enabled),
                "current_thread_mcps": thread_mcps,
                "summary": format!(
                    "{} MCP server `{}`",
                    if enabled { "Enabled" } else { "Disabled" },
                    updated.name
                ),
            }))
        }
        "check" => {
            let srv = rt
                .mcp_store
                .get(name)
                .ok_or_else(|| anyhow!("MCP server `{name}` not found"))?;
            let is_playwright = srv.name.eq_ignore_ascii_case("playwright")
                || srv.args.iter().any(|a| a.contains("@playwright/mcp"));
            let cdp = if is_playwright {
                let status = rt.browser.status().await;
                if status.running {
                    Some(status.cdp_endpoint)
                } else {
                    None
                }
            } else {
                None
            };
            let probe = probe_mcp_server(&srv, cdp).await;
            let status_str = probe.status.clone();
            let detail = probe.health_detail.clone();
            rt.mcp_store.record_probe(name, probe);
            emit_ui_refresh(
                rt,
                ctx,
                "control_plane.mcp_probed",
                json!({ "name": srv.name, "status": status_str }),
            );
            Ok(json!({
                "action": "check",
                "server": redact_mcp_api_json(rt.mcp_store.server_to_api_json(&srv), false),
                "summary": format!("MCP `{}`: {}", srv.name, detail),
            }))
        }
        other => Err(anyhow!("unsupported MCP action `{other}`")),
    }
}

fn tool_delete_mcp(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolContext,
    args: &Value,
) -> Result<Value> {
    let name = opt_str(args, "name").ok_or_else(|| anyhow!("`name` is required"))?;
    let deleted = rt.mcp_store.delete_server(name)?;
    if !deleted {
        return Err(anyhow!("MCP server `{name}` not found"));
    }
    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.mcp_deleted",
        json!({ "name": name }),
    );
    Ok(json!({
        "deleted": true,
        "name": name,
        "summary": format!("Deleted MCP server `{name}`"),
    }))
}

// ---------------------------------------------------------------------------
// Group F: Memory & Personal Knowledge Base (LLM Wiki)
// ---------------------------------------------------------------------------

fn tool_memory_search(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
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

fn tool_memory_save(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolContext,
    args: &Value,
) -> Result<Value> {
    let key = opt_str(args, "key").ok_or_else(|| anyhow!("`key` is required"))?;
    let value = opt_str(args, "value").ok_or_else(|| anyhow!("`value` is required"))?;
    let scope = opt_str(args, "scope").unwrap_or("global");

    let record = rt.db.upsert_memory_record(scope, key, value)?;
    let _ = rt.kb.upsert_remembered_fact(scope, key, value);
    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.memory_updated",
        json!({ "scope": scope, "key": key }),
    );
    Ok(json!({
        "saved": true,
        "key": record.key,
        "scope": record.scope,
        "record": record,
        "mirrored_to": "wiki/preferences/remembered-facts.md",
        "summary": format!("Saved memory `{key}` ({scope})"),
    }))
}

fn tool_memory_delete(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolContext,
    args: &Value,
) -> Result<Value> {
    let deleted = if let Some(id) = opt_str(args, "id") {
        rt.db.delete_memory(id)?
    } else if let Some(key) = opt_str(args, "key") {
        let scope = opt_str(args, "scope").unwrap_or("global");
        rt.db.delete_memory_by_key(scope, key)?
    } else {
        return Err(anyhow!("provide either `id` or `key` to delete a memory"));
    };

    if deleted {
        emit_ui_refresh(rt, ctx, "control_plane.memory_updated", json!({ "deleted": true }));
    }

    Ok(json!({
        "deleted": deleted,
        "summary": if deleted { "Deleted memory entry" } else { "Memory entry not found" },
    }))
}

fn tool_kb_overview(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let include_index = opt_bool(args, "include_index").unwrap_or(true);
    let include_log_tail = opt_bool(args, "include_log_tail").unwrap_or(false);
    let include_schema = opt_bool(args, "include_schema").unwrap_or(false);

    let ov = rt.kb.overview()?;
    let wiki_pages: Vec<Value> = ov
        .wiki_pages
        .iter()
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
        "wiki_pages": wiki_pages,
        "raw_sources": raw_sources,
        "summary": format!(
            "{} wiki pages, {} raw sources, {} links ({} broken)",
            ov.stats.wiki_count,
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

fn tool_kb_read(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let path = opt_str(args, "path").ok_or_else(|| anyhow!("`path` is required"))?;
    let page = rt.kb.read_page(path)?;
    Ok(json!({
        "page": page,
        "summary": format!("Read `{}` ({} words)", page.path, page.word_count),
    }))
}

fn tool_kb_write(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolContext,
    args: &Value,
) -> Result<Value> {
    let path = opt_str(args, "path").ok_or_else(|| anyhow!("`path` is required"))?;
    let content = args
        .get("content")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow!("`content` is required"))?;
    let log_note = opt_str(args, "log_note");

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
        json!({ "path": page.path, "title": page.title }),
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

fn tool_kb_ingest(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolContext,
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

fn tool_kb_lint(rt: &Arc<AgentRuntime>) -> Result<Value> {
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

fn tool_kb_delete(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolContext,
    args: &Value,
) -> Result<Value> {
    let path = opt_str(args, "path").ok_or_else(|| anyhow!("`path` is required"))?;
    let deleted = rt.kb.delete_page(path)?;
    if !deleted {
        return Err(anyhow!("knowledge base page `{path}` not found"));
    }
    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.kb_updated",
        json!({ "deleted": path }),
    );
    Ok(json!({
        "deleted": true,
        "path": path,
        "summary": format!("Deleted KB page `{path}`"),
    }))
}

// ---------------------------------------------------------------------------
// Group H: Notifications (Microsoft Teams Webhook)
// ---------------------------------------------------------------------------

async fn tool_send_teams_notification(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolContext,
    args: &Value,
) -> Result<Value> {
    let title = opt_str(args, "title").ok_or_else(|| anyhow!("`title` is required"))?;
    let summary = opt_str(args, "summary").ok_or_else(|| anyhow!("`summary` is required"))?;
    let severity = opt_str(args, "severity").unwrap_or("info");
    let include_thread_link = opt_bool(args, "include_thread_link").unwrap_or(true);

    let notif_cfg = rt.notifications_config();
    let webhook_env = if notif_cfg.teams_webhook_url_env.trim().is_empty() {
        "TEAMS_WEBHOOK_URL"
    } else {
        notif_cfg.teams_webhook_url_env.trim()
    };

    let webhook_url = rt.secrets.get_non_placeholder(webhook_env).ok_or_else(|| {
        anyhow!(
            "Microsoft Teams webhook `{webhook_env}` is not configured. Add it in Settings → Secrets (or Settings → Notifications) first."
        )
    })?;

    let mut owned_facts: Vec<(String, String)> = Vec::new();
    if let Some(facts_val) = args.get("facts") {
        if let Some(arr) = facts_val.as_array() {
            for item in arr {
                let key = item
                    .get("title")
                    .or_else(|| item.get("name"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let val = item.get("value").and_then(|v| match v {
                    Value::String(s) => Some(s.clone()),
                    Value::Null => None,
                    other => Some(other.to_string()),
                });
                if let (Some(k), Some(v)) = (key, val) {
                    owned_facts.push((k.to_string(), v));
                }
            }
        } else if let Some(map) = facts_val.as_object() {
            for (k, v) in map {
                let val = match v {
                    Value::String(s) => s.clone(),
                    Value::Null => continue,
                    other => other.to_string(),
                };
                owned_facts.push((k.clone(), val));
            }
        }
    }
    let fact_refs: Vec<(&str, String)> = owned_facts
        .iter()
        .map(|(k, v)| (k.as_str(), v.clone()))
        .collect();

    let action_url = if include_thread_link && !notif_cfg.ui_base_url.trim().is_empty() {
        Some(crate::notifications::build_action_url(
            &notif_cfg.ui_base_url,
            Some(&ctx.thread_id),
            Some("chat"),
        ))
    } else {
        None
    };

    let result = crate::teams_webhook::post_teams_notification(
        &webhook_url,
        title,
        summary,
        severity,
        action_url.as_deref(),
        &fact_refs,
    )
    .await?;

    Ok(json!({
        "sent": true,
        "status": result.get("status").cloned().unwrap_or(json!(200)),
        "format": result.get("format").cloned().unwrap_or(json!("adaptive_card")),
        "title": title,
        "severity": severity,
        "action_url": action_url,
        "summary": format!("Sent Microsoft Teams notification `{title}`"),
    }))
}

// ---------------------------------------------------------------------------
// Group G: Multi-Agent Swarm Orchestration
// ---------------------------------------------------------------------------

async fn tool_swarm_create(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolContext,
    args: &Value,
) -> Result<Value> {
    let goal = opt_str(args, "goal")
        .ok_or_else(|| anyhow!("`goal` is required"))?
        .to_string();
    let title = opt_str(args, "title").map(|s| s.to_string());
    let working_directory = opt_str(args, "working_directory").map(|s| s.to_string());

    let detail = crate::swarm::create_swarm(
        rt,
        CreateSwarmRequest {
            title,
            goal,
            working_directory,
            coordinator_thread_id: Some(ctx.thread_id.clone()),
            workers: Vec::new(),
            auto_start_coordinator: false,
        },
    )
    .await?;

    Ok(json!({
        "swarm": detail.swarm,
        "messages": detail.messages,
        "summary": format!("Created swarm `{}` ({})", detail.swarm.title, detail.swarm.id),
    }))
}

async fn tool_swarm_add_worker(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let roster_name = opt_str(args, "roster_name")
        .ok_or_else(|| anyhow!("`roster_name` is required"))?
        .to_string();
    let brief = opt_str(args, "brief")
        .ok_or_else(|| anyhow!("`brief` is required"))?
        .to_string();

    let worker = crate::swarm::add_worker(
        rt,
        swarm_id,
        AddSwarmWorkerRequest {
            roster_name,
            agent_id: opt_str(args, "agent_id").map(|s| s.to_string()),
            archetype: opt_str(args, "archetype").and_then(jarvis_core::ArchetypeId::from_db),
            role: opt_str(args, "role").map(|s| s.to_string()),
            model: opt_str(args, "model").map(|s| s.to_string()),
            workspace_mode: opt_str(args, "workspace_mode").map(|s| s.to_string()),
            brief: Some(brief),
        },
    )
    .await?;

    Ok(json!({
        "worker": worker,
        "summary": format!(
            "Spawned worker `@{}` (agent `{}`, workspace `{}`) in swarm `{}`",
            worker.roster_name, worker.agent_id, worker.workspace_mode, swarm_id
        ),
    }))
}

async fn tool_swarm_post(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let sender = opt_str(args, "sender").unwrap_or("coordinator");
    let content = opt_str(args, "content").ok_or_else(|| anyhow!("`content` is required"))?;
    let kind = opt_str(args, "kind").unwrap_or("update");

    let msg = crate::swarm::post_board_message(rt, swarm_id, sender, content, kind).await?;

    Ok(json!({
        "message": msg,
        "summary": format!("Posted message #{} as `{}` to swarm `{}`", msg.seq, msg.sender, swarm_id),
    }))
}

fn tool_swarm_read_board(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let since_seq = args.get("since_seq").and_then(|v| v.as_i64());
    let limit = opt_usize(args, "limit").unwrap_or(50).clamp(1, 200);

    let swarm = rt
        .db
        .get_swarm(swarm_id)?
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` not found"))?;
    let messages = rt.db.list_swarm_messages(swarm_id, since_seq, limit)?;

    Ok(json!({
        "swarm": swarm,
        "messages": messages,
    }))
}

fn tool_swarm_read_worker(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let worker_raw = opt_str(args, "worker").ok_or_else(|| anyhow!("`worker` is required"))?;
    let worker_key = worker_raw.trim().trim_start_matches('@').trim();
    if worker_key.is_empty() {
        return Err(anyhow!("`worker` must not be empty"));
    }
    let limit = opt_usize(args, "limit").unwrap_or(40).clamp(1, 100);

    let worker = rt
        .db
        .find_swarm_worker(swarm_id, worker_key)?
        .ok_or_else(|| anyhow!("worker `{worker_raw}` not found in swarm `{swarm_id}`"))?;

    let all_msgs = rt.db.list_messages(&worker.thread_id, 500)?;
    let total = all_msgs.len();
    let skip = total.saturating_sub(limit);
    let redact = rt.redact_secrets_enabled();

    let messages: Vec<Value> = all_msgs
        .into_iter()
        .skip(skip)
        .map(|m| {
            let content = if redact {
                crate::redact::redact_str(&m.content)
            } else {
                m.content
            };
            let reasoning_text = m.reasoning_text.map(|r| {
                let cleaned = if redact {
                    crate::redact::redact_str(&r)
                } else {
                    r
                };
                truncate_str(&cleaned, 2000)
            });
            let tool_calls = if let Some(tool_name) = m.tool_name {
                json!([{
                    "tool_name": tool_name,
                    "tool_args": m.tool_args,
                }])
            } else {
                json!([])
            };
            json!({
                "id": m.id,
                "role": m.role,
                "agent_id": m.agent_id,
                "content": truncate_str(&content, 4000),
                "reasoning_text": reasoning_text,
                "tool_calls": tool_calls,
                "created_at": m.created_at,
            })
        })
        .collect();

    Ok(json!({
        "worker": {
            "id": worker.id,
            "roster_name": worker.roster_name,
            "agent_id": worker.agent_id,
            "role": worker.role,
            "status": worker.status,
            "thread_id": worker.thread_id,
            "workspace_mode": worker.workspace_mode,
            "worktree_path": worker.worktree_path,
            "last_summary": worker.last_summary,
        },
        "total_messages": total,
        "messages": messages,
        "summary": format!(
            "Read {} of {} messages for worker `@{}` ({})",
            messages.len(),
            total,
            worker.roster_name,
            worker.status
        ),
    }))
}

async fn tool_swarm_update_status(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let status = opt_str(args, "status").ok_or_else(|| anyhow!("`status` is required"))?;

    let swarm = crate::swarm::update_swarm_status(rt, swarm_id, status)
        .await?
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` not found"))?;

    Ok(json!({
        "swarm": swarm,
        "summary": format!(
            "Updated swarm `{}` ({}) status to `{}`",
            swarm.title, swarm.id, swarm.status
        ),
    }))
}

async fn tool_swarm_stop_worker(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let worker_id = opt_str(args, "worker_id").ok_or_else(|| anyhow!("`worker_id` is required"))?;

    let worker = crate::swarm::stop_worker(rt, swarm_id, worker_id).await?;

    Ok(json!({
        "worker": worker,
        "summary": format!("Stopped worker `@{}` in swarm `{}`", worker.roster_name, swarm_id),
    }))
}

async fn tool_swarm_stop_swarm(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let reason = opt_str(args, "reason");
    let status = opt_str(args, "status");

    let swarm = crate::swarm::stop_swarm(rt, swarm_id, reason, status)
        .await?
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` not found"))?;

    Ok(json!({
        "swarm": swarm,
        "summary": format!(
            "Stopped swarm `{}` ({}) -> status `{}`",
            swarm.title, swarm.id, swarm.status
        ),
    }))
}

async fn tool_swarm_retry_worker(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let worker = opt_str(args, "worker")
        .or_else(|| opt_str(args, "worker_id"))
        .ok_or_else(|| anyhow!("`worker` is required"))?;
    let instruction = opt_str(args, "instruction");

    let updated = crate::swarm::retry_worker(rt, swarm_id, worker, instruction).await?;

    Ok(json!({
        "worker": updated,
        "summary": format!(
            "Retried worker `@{}` in swarm `{}` (status: `{}`)",
            updated.roster_name, swarm_id, updated.status
        ),
    }))
}

fn tool_swarm_worktree_diff(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let worker = opt_str(args, "worker")
        .or_else(|| opt_str(args, "worker_id"))
        .ok_or_else(|| anyhow!("`worker` is required"))?;

    let diff = crate::swarm::get_worker_worktree_diff(rt, swarm_id, worker)?;

    Ok(json!({
        "diff": diff,
        "summary": if diff.has_changes {
            format!(
                "Worktree for `@{}` has {} changed file(s)",
                diff.roster_name,
                diff.changed_files.len()
            )
        } else {
            format!("Worktree for `@{}` has no changes", diff.roster_name)
        },
    }))
}

async fn tool_swarm_merge_worktree(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let worker = opt_str(args, "worker")
        .or_else(|| opt_str(args, "worker_id"))
        .ok_or_else(|| anyhow!("`worker` is required"))?;
    let commit_message = opt_str(args, "commit_message").map(|s| s.to_string());
    let cleanup_worktree = opt_bool(args, "cleanup_worktree").unwrap_or(false);

    let result = crate::swarm::merge_worker_worktree(
        rt,
        swarm_id,
        worker,
        MergeSwarmWorktreeRequest {
            commit_message,
            cleanup_worktree,
        },
    )
    .await?;

    Ok(json!({
        "result": result,
        "summary": result.summary,
    }))
}

async fn tool_swarm_set_worker_model(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let worker = opt_str(args, "worker")
        .or_else(|| opt_str(args, "worker_id"))
        .ok_or_else(|| anyhow!("`worker` is required"))?;
    let model = opt_str(args, "model").ok_or_else(|| anyhow!("`model` is required"))?;
    let reason = opt_str(args, "reason");

    let updated =
        crate::swarm::set_worker_model(rt, swarm_id, worker, model, reason).await?;

    Ok(json!({
        "worker": updated,
        "summary": format!(
            "Switched worker `@{}` model to `{}` in swarm `{}`",
            updated.roster_name, model, swarm_id
        ),
    }))
}

// ---------------------------------------------------------------------------
// Native Tasks & Smart Reminders Tools
// ---------------------------------------------------------------------------

fn emit_task_updated(rt: &AgentRuntime, ctx: &AppToolContext, action: &str, payload: Value) {
    let _ = rt.bus.publish(BusEvent::new(
        format!("task.{action}"),
        EventKind::TaskUpdated,
        Some(ctx.agent_id.clone()),
        Some(ctx.thread_id.clone()),
        Some(ctx.run_id.clone()),
        ctx.correlation.clone(),
        payload,
    ));
}

fn tool_create_tasks(rt: &AgentRuntime, ctx: &AppToolContext, args: &Value) -> Result<Value> {
    let req: CreateTasksRequest = serde_json::from_value(args.clone()).map_err(|err| {
        anyhow!("invalid arguments for jarvis_create_tasks (expected `tasks: [...]` or `title`): {err}")
    })?;
    let mut items: Vec<CreateTaskItem> = req.into_items();
    if items.is_empty() {
        return Err(anyhow!("at least one task item is required"));
    }

    let mut created = Vec::with_capacity(items.len());
    for item in &mut items {
        if item
            .source_thread_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
        {
            item.source_thread_id = Some(ctx.thread_id.clone());
        }
        let record = rt.db.create_task(item)?;
        created.push(record);
    }

    emit_task_updated(
        rt,
        ctx,
        "created",
        json!({ "action": "created", "count": created.len(), "tasks": &created }),
    );

    Ok(json!({
        "count": created.len(),
        "created": created,
    }))
}

fn tool_list_tasks(rt: &AgentRuntime, args: &Value) -> Result<Value> {
    let due_before = match opt_str(args, "due_before") {
        Some(s) => Some(parse_task_timestamp(s)?),
        None => None,
    };
    let due_after = match opt_str(args, "due_after") {
        Some(s) => Some(parse_task_timestamp(s)?),
        None => None,
    };
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .map(|n| (n as usize).clamp(1, 200))
        .or(Some(50));

    let filter = TaskQueryFilter {
        status: opt_str(args, "status").map(str::to_string),
        overdue_only: opt_bool(args, "overdue_only").unwrap_or(false),
        due_before,
        due_after,
        no_due_date: opt_bool(args, "no_due_date").unwrap_or(false),
        priority: opt_str(args, "priority").map(str::to_string),
        project: opt_str(args, "project").map(str::to_string),
        tag: opt_str(args, "tag").map(str::to_string),
        search: opt_str(args, "search").map(str::to_string),
        limit,
    };

    let (tasks, summary) = rt.db.list_tasks(&filter)?;
    Ok(json!({
        "summary": summary,
        "tasks": tasks,
    }))
}

fn tool_update_task(rt: &AgentRuntime, ctx: &AppToolContext, args: &Value) -> Result<Value> {
    let id_or_title = opt_str(args, "id_or_title")
        .ok_or_else(|| anyhow!("`id_or_title` is required"))?;
    let found = rt
        .db
        .find_task_by_id_or_title(id_or_title)?
        .ok_or_else(|| anyhow!("no matching task found for `{id_or_title}`"))?;

    let patch: UpdateTaskRequest = serde_json::from_value(args.clone())
        .map_err(|err| anyhow!("invalid update fields for jarvis_update_task: {err}"))?;
    let updated = rt
        .db
        .update_task(&found.id, &patch)?
        .ok_or_else(|| anyhow!("task `{}` no longer exists", found.id))?;

    emit_task_updated(
        rt,
        ctx,
        "updated",
        json!({ "action": "updated", "task": &updated }),
    );

    Ok(json!({
        "task": updated,
    }))
}

fn tool_delete_task(rt: &AgentRuntime, ctx: &AppToolContext, args: &Value) -> Result<Value> {
    let id_or_title = opt_str(args, "id_or_title")
        .ok_or_else(|| anyhow!("`id_or_title` is required"))?;
    let found = rt
        .db
        .find_task_by_id_or_title(id_or_title)?
        .ok_or_else(|| anyhow!("no matching task found for `{id_or_title}`"))?;

    let deleted = rt.db.delete_task(&found.id)?;
    if deleted {
        emit_task_updated(
            rt,
            ctx,
            "deleted",
            json!({ "action": "deleted", "id": found.id, "title": found.title }),
        );
    }

    Ok(json!({
        "deleted": deleted,
        "id": found.id,
        "title": found.title,
    }))
}

const RESERVED_CUSTOM_EVENT_PREFIXES: &[&str] = &[
    "control_plane.",
    "swarm.",
    "task.",
    "agent.",
    "thread.",
    "approval.",
    "clarification.",
];

fn tool_emit_event(rt: &AgentRuntime, ctx: &AppToolContext, args: &Value) -> Result<Value> {
    let raw_topic = opt_str(args, "topic").ok_or_else(|| anyhow!("`topic` is required"))?;
    let clean_topic = raw_topic.trim().to_ascii_lowercase();
    if clean_topic.is_empty()
        || clean_topic.starts_with('.')
        || clean_topic.ends_with('.')
        || clean_topic.contains("..")
        || !clean_topic
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
    {
        return Err(anyhow!(
            "invalid event topic `{raw_topic}`: must be non-empty dot-separated segments using [a-z0-9._-]"
        ));
    }

    if let Some(prefix) = RESERVED_CUSTOM_EVENT_PREFIXES
        .iter()
        .find(|p| clean_topic.starts_with(**p))
    {
        return Err(anyhow!(
            "event topic `{clean_topic}` uses reserved internal prefix `{prefix}` and cannot be emitted by agents"
        ));
    }

    let max_hops = rt.guardrails_config().max_event_hops;
    if ctx.correlation.hop_count >= max_hops {
        return Err(anyhow!(
            "cannot emit event `{clean_topic}`: max_event_hops guardrail reached (hop {} >= max {})",
            ctx.correlation.hop_count,
            max_hops
        ));
    }

    let mut payload_map = match args.get("payload") {
        None | Some(Value::Null) => serde_json::Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return Err(anyhow!("`payload` must be a JSON object")),
    };
    if let Some(summary) = opt_str(args, "summary") {
        payload_map.insert("summary".to_string(), json!(summary));
    }
    if let Some(external_id) = opt_str(args, "external_id") {
        payload_map.insert("external_id".to_string(), json!(external_id));
    }
    payload_map
        .entry("source".to_string())
        .or_insert_with(|| json!(ctx.agent_id));

    let mut matched_agents: Vec<String> = Vec::new();
    if let Ok(guard) = rt.agents.read() {
        for agent in guard.values() {
            if !agent.meta.enabled || agent.meta.archived || agent.meta.id == ctx.agent_id {
                continue;
            }
            let matched = agent.meta.triggers.iter().any(|t| match t {
                TriggerSpec::Event { topic: pat } => {
                    crate::scheduler::event_topic_matches(pat, &clean_topic)
                }
                _ => false,
            });
            if matched {
                matched_agents.push(agent.meta.id.clone());
            }
        }
    }
    matched_agents.sort();

    let event = BusEvent::new(
        clean_topic.clone(),
        EventKind::InboxEventReceived,
        Some(ctx.agent_id.clone()),
        Some(ctx.thread_id.clone()),
        Some(ctx.run_id.clone()),
        ctx.correlation.clone(),
        Value::Object(payload_map),
    );
    let event_id = event.id.clone();
    rt.bus.publish(event)?;

    Ok(json!({
        "emitted": true,
        "event_id": event_id,
        "topic": clean_topic,
        "matched_agents": matched_agents,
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
    use jarvis_core::{HarnessCapabilities, HarnessToolSummary, JarvisConfig};
    use tokio::sync::mpsc;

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
                content: "ok".to_string(),
                reasoning_text: None,
                already_committed: false,
                tool_executions: Vec::new(),
            })
        }
        async fn respond_permission(&self, _: &str, _: bool, _: &str, _: Option<String>) -> Result<()> {
            Ok(())
        }
        async fn configure_session(&self, _: &str, _: Option<&str>, _: Option<&str>) -> Result<()> {
            Ok(())
        }
        async fn respond_user_input(&self, _: &str, _: String, _: bool, _: bool) -> Result<()> {
            Ok(())
        }
        async fn respond_tool_invocation(&self, _: &str, _: bool, _: String, _: Option<String>) -> Result<()> {
            Ok(())
        }
        async fn cancel_session(&self, _: &str, _: Option<&str>) -> Result<()> {
            Ok(())
        }
        async fn delete_session(&self, _: &str) -> Result<()> {
            Ok(())
        }
    }

    struct TestDir(PathBuf);
    impl TestDir {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("jarvis-app-tools-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&p).expect("create test temp dir");
            Self(p)
        }
        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn make_test_runtime() -> (TestDir, Arc<AgentRuntime>, AppToolContext) {
        let dir = TestDir::new();
        let mut cfg = JarvisConfig::default();
        cfg.daemon.db_path = dir.path().join("jarvis.db").to_string_lossy().to_string();
        cfg.daemon.agents_dir = dir.path().join("agents").to_string_lossy().to_string();
        cfg.daemon.mcp_config_path = dir.path().join("mcp.json").to_string_lossy().to_string();
        cfg.daemon.knowledge_dir = dir.path().join("knowledge").to_string_lossy().to_string();

        let jarvis_dir = dir.path().join("agents").join("jarvis");
        fs::create_dir_all(&jarvis_dir).unwrap();
        let jarvis_md = "---\nid: jarvis\nname: Jarvis\nversion: 1.0.0\ndescription: Primary assistant\nenabled: true\ntriggers:\n  - type: manual\n---\n\n# Jarvis\n";
        fs::write(jarvis_dir.join("AGENT.md"), jarvis_md).unwrap();

        let db = Arc::new(Database::open(&dir.path().join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(db.clone(), 3));
        let mcp_store = Arc::new(
            McpStore::load_or_migrate(dir.path().join("mcp.json"), &[]).unwrap(),
        );
        let kb = Arc::new(KnowledgeBase::open(dir.path().join("knowledge")).unwrap());
        let agents = jarvis_core::agent::load_agents_from_dir(&dir.path().join("agents")).unwrap();
        let harness: Arc<dyn AgentHarness> = Arc::new(DummyHarness);
        let rt = Arc::new(AgentRuntime::new(cfg, db.clone(), bus, harness, mcp_store, kb, agents));
        rt.register_tool_executor(Arc::new(AppToolRegistry::new(Arc::clone(&rt))));
        let thread = db.create_thread("jarvis", "Main Thread").unwrap();
        let run = db.create_run("jarvis", &thread.id, "corr-1", "test").unwrap();
        let ctx = AppToolContext {
            agent_id: "jarvis".to_string(),
            thread_id: thread.id,
            run_id: run.id,
            correlation: CorrelationContext::root(),
        };
        (dir, rt, ctx)
    }

    #[tokio::test]
    async fn automation_lifecycle_and_thread_listing() {
        let (_dir, rt, ctx) = make_test_runtime();

        // Create automation
        let created = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_upsert_automation",
            &json!({
                "name": "Morning Digest",
                "description": "Summarize open work every weekday at 9am UTC",
                "instructions": "# Morning Digest\nReview recent runs and summarize priorities.",
                "triggers": [
                    { "type": "cron", "expression": "0 9 * * 1-5" },
                    { "type": "manual" }
                ],
                "enabled": true
            }),
        )
        .await
        .expect("create automation");
        assert_eq!(created["action"], "created");
        assert_eq!(created["automation"]["id"], "morning-digest");
        assert_eq!(created["automation"]["enabled"], true);

        // List agents reflects new automation
        let agents = execute_app_tool(&rt, &ctx, "jarvis_list_agents", &json!({}))
            .await
            .expect("list agents");
        assert_eq!(agents["total_agents"], 2);
        assert_eq!(agents["automations_count"], 1);

        // Toggle off
        let toggled = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_toggle_automation",
            &json!({ "id": "morning-digest", "enabled": false }),
        )
        .await
        .expect("toggle automation");
        assert_eq!(toggled["automation"]["enabled"], false);

        // Partial update preserves instructions & updates description
        let updated = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_upsert_automation",
            &json!({
                "id": "morning-digest",
                "description": "Updated weekday digest"
            }),
        )
        .await
        .expect("update automation");
        assert_eq!(updated["action"], "updated");
        assert_eq!(updated["automation"]["description"], "Updated weekday digest");
        assert!(updated["automation"]["instructions"]
            .as_str()
            .unwrap()
            .contains("Morning Digest"));

        // Threads list includes current active thread
        let threads = execute_app_tool(&rt, &ctx, "jarvis_list_threads", &json!({}))
            .await
            .expect("list threads");
        assert_eq!(threads["returned_count"], 1);
        assert_eq!(threads["threads"][0]["is_current_thread"], true);
        assert_eq!(threads["threads"][0]["is_active"], true);

        // Delete automation
        let deleted = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_delete_automation",
            &json!({ "id": "morning-digest" }),
        )
        .await
        .expect("delete automation");
        assert_eq!(deleted["deleted"], true);
    }

    #[tokio::test]
    async fn mcp_and_memory_kb_lifecycle() {
        let (_dir, rt, ctx) = make_test_runtime();

        // Add MCP server and attach to current thread
        let added = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_manage_mcp",
            &json!({
                "action": "add",
                "name": "github",
                "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-github"],
                "env": { "GITHUB_TOKEN": "${env:GITHUB_TOKEN}", "RAW_SECRET": "super-secret" },
                "apply_to_current_thread": true
            }),
        )
        .await
        .expect("add mcp");
        assert_eq!(added["server"]["name"], "github");
        assert_eq!(added["server"]["env"]["GITHUB_TOKEN"], "${env:GITHUB_TOKEN}");
        assert_eq!(added["server"]["env"]["RAW_SECRET"], "[REDACTED]");

        // List MCPs confirms enabled_on_current_thread
        let listed = execute_app_tool(&rt, &ctx, "jarvis_list_mcps", &json!({}))
            .await
            .expect("list mcps");
        assert_eq!(listed["total_servers"], 1);
        assert_eq!(listed["servers"][0]["enabled_on_current_thread"], true);

        // Save atomic memory + write KB page + unified search
        let saved = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_memory_save",
            &json!({
                "key": "pref.language",
                "value": "User strongly prefers Rust and concise bullet summaries"
            }),
        )
        .await
        .expect("save memory");
        assert_eq!(saved["saved"], true);

        let kb_written = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_kb_write",
            &json!({
                "path": "wiki/projects/jarvis-control-plane.md",
                "content": "---\ntitle: Jarvis Control Plane\nsummary: Local-first AI control plane in Rust\ntags: [rust, jarvis]\n---\n\n# Jarvis Control Plane\n\nBuilt with Rust and [[overview]].\n",
                "log_note": "documented architecture"
            }),
        )
        .await
        .expect("kb write");
        assert_eq!(kb_written["saved"], true);
        assert_eq!(kb_written["broken_outbound_links"].as_array().unwrap().len(), 0);

        // Multi-word tokenized unified search finds both atomic memory and KB page
        let hits = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_memory_search",
            &json!({ "query": "rust preferences", "include_kb": true }),
        )
        .await
        .expect("memory search");
        assert!(hits["memories"].as_array().unwrap().len() >= 1);
        assert!(hits["kb_hits"].as_array().unwrap().len() >= 1);

        // Lint passes cleanly
        let lint = execute_app_tool(&rt, &ctx, "jarvis_kb_lint", &json!({}))
            .await
            .expect("kb lint");
        assert_eq!(lint["report"]["broken_links"].as_array().unwrap().len(), 0);

        // Delete atomic memory by key
        let del_mem = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_memory_delete",
            &json!({ "key": "pref.language", "scope": "global" }),
        )
        .await
        .expect("delete memory");
        assert_eq!(del_mem["deleted"], true);
    }

    #[tokio::test]
    async fn control_plane_approval_policy_gates_mcp_and_permission_changes() {
        let (_dir, rt, ctx) = make_test_runtime();

        // Seed two MCP servers: `time` (disabled) and `fetch` (enabled + attached to thread)
        rt.mcp_store
            .add_server(McpServerConfig {
                name: "time".to_string(),
                transport_type: Some("stdio".to_string()),
                command: "uvx".to_string(),
                args: vec!["mcp-server-time".to_string()],
                url: None,
                headers: HashMap::new(),
                env: HashMap::new(),
                cwd: None,
                tools: Vec::new(),
                timeout_ms: None,
                description: None,
                category: None,
                enabled: false,
            })
            .expect("seed disabled time mcp");
        rt.mcp_store
            .add_server(McpServerConfig {
                name: "fetch".to_string(),
                transport_type: Some("stdio".to_string()),
                command: "uvx".to_string(),
                args: vec!["mcp-server-fetch".to_string()],
                url: None,
                headers: HashMap::new(),
                env: HashMap::new(),
                cwd: None,
                tools: Vec::new(),
                timeout_ms: None,
                description: None,
                category: None,
                enabled: true,
            })
            .expect("seed enabled fetch mcp");
        sync_mcp_on_thread(&rt, &ctx.thread_id, "fetch", true).expect("attach fetch to thread");

        // Read-only listing is never gated
        assert!(app_tool_approval_reason(&rt, &ctx, "jarvis_list_mcps", &json!({})).is_none());

        // Probing an already-enabled & thread-attached MCP is frictionless
        assert!(app_tool_approval_reason(
            &rt,
            &ctx,
            "jarvis_manage_mcp",
            &json!({ "action": "check", "name": "fetch" })
        )
        .is_none());

        // Probing a disabled MCP IS gated
        let check_disabled = app_tool_approval_reason(
            &rt,
            &ctx,
            "jarvis_manage_mcp",
            &json!({ "action": "check", "name": "time" }),
        );
        assert!(check_disabled.is_some());

        // Toggling, adding, or updating an MCP is ALWAYS gated
        let toggle_reason = app_tool_approval_reason(
            &rt,
            &ctx,
            "jarvis_manage_mcp",
            &json!({
                "action": "toggle",
                "name": "time",
                "enabled": true,
                "apply_to_current_thread": true
            }),
        )
        .expect("toggle must require approval");
        assert!(toggle_reason.contains("Enable MCP server `time`"));
        assert!(app_tool_approval_reason(
            &rt,
            &ctx,
            "jarvis_manage_mcp",
            &json!({ "action": "add", "name": "new-srv", "command": "npx" })
        )
        .is_some());
        assert!(app_tool_approval_reason(
            &rt,
            &ctx,
            "jarvis_manage_mcp",
            &json!({ "action": "update", "name": "fetch", "description": "updated" })
        )
        .is_some());

        // Thread rename is frictionless, but attaching MCPs or changing permission_mode is gated
        assert!(app_tool_approval_reason(
            &rt,
            &ctx,
            "jarvis_manage_thread",
            &json!({ "action": "update", "title": "Renamed Thread" })
        )
        .is_none());
        let attach_reason = app_tool_approval_reason(
            &rt,
            &ctx,
            "jarvis_manage_thread",
            &json!({ "action": "update", "enabled_mcp_servers": ["fetch", "time"] }),
        )
        .expect("attaching mcp via manage_thread must require approval");
        assert!(attach_reason.contains("time"));

        let perm_reason = app_tool_approval_reason(
            &rt,
            &ctx,
            "jarvis_manage_thread",
            &json!({ "action": "update", "permission_mode": "allow-all" }),
        )
        .expect("changing permission_mode must require approval");
        assert!(perm_reason.contains("allow-all"));

        // Destructive deletes remain gated
        for (tool, args) in [
            ("jarvis_delete_mcp", json!({ "name": "time" })),
            ("jarvis_delete_thread", json!({ "thread_id": "t-1" })),
            ("jarvis_delete_automation", json!({ "id": "a-1" })),
            ("jarvis_kb_delete", json!({ "path": "wiki/x.md" })),
        ] {
            assert!(
                app_tool_approval_reason(&rt, &ctx, tool, &args).is_some(),
                "{tool} must require approval"
            );
        }
    }

    #[tokio::test]
    async fn harness_app_tool_approval_gate_blocks_reject_and_runs_approve() {
        let (_dir, rt, ctx) = make_test_runtime();

        rt.mcp_store
            .add_server(McpServerConfig {
                name: "time".to_string(),
                transport_type: Some("stdio".to_string()),
                command: "uvx".to_string(),
                args: vec!["mcp-server-time".to_string()],
                url: None,
                headers: HashMap::new(),
                env: HashMap::new(),
                cwd: None,
                tools: Vec::new(),
                timeout_ms: None,
                description: None,
                category: None,
                enabled: false,
            })
            .expect("seed disabled time mcp");

        // 1. Rejection leaves `time` disabled and returns explicit rejection error to LLM
        let rt_call = Arc::clone(&rt);
        let ctx_call = crate::execution::ports::AppToolCallContext::from(&ctx);
        let reject_task = tokio::spawn(async move {
            rt_call
                .execute_harness_app_tool(
                    &ctx_call,
                    "jarvis_manage_mcp",
                    &json!({
                        "action": "toggle",
                        "name": "time",
                        "enabled": true,
                        "apply_to_current_thread": true
                    }),
                    1,
                )
                .await
        });

        // Wait until the pending approval is persisted
        let mut approval_id = None;
        for _ in 0..40 {
            let pending = rt.db.list_approvals(true).unwrap();
            if let Some(a) = pending.first() {
                approval_id = Some(a.id.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        let aid = approval_id.expect("approval should be created for toggle");
        rt.resolve_approval(&aid, false, "once", Some("Keep time off".to_string()))
            .await
            .expect("reject approval");

        let (ok, text, err) = reject_task.await.expect("join reject task");
        assert!(!ok);
        assert!(text.contains("Rejected by user"));
        assert!(text.contains("Keep time off"));
        assert_eq!(err.as_deref(), Some("Rejected by user"));
        assert!(
            !rt.mcp_store.get("time").unwrap().enabled,
            "time MCP must remain disabled after rejection"
        );

        // 2. Approval enables `time` and attaches it to the thread
        let rt_call2 = Arc::clone(&rt);
        let ctx_call2 = crate::execution::ports::AppToolCallContext::from(&ctx);
        let approve_task = tokio::spawn(async move {
            rt_call2
                .execute_harness_app_tool(
                    &ctx_call2,
                    "jarvis_manage_mcp",
                    &json!({
                        "action": "toggle",
                        "name": "time",
                        "enabled": true,
                        "apply_to_current_thread": true
                    }),
                    2,
                )
                .await
        });

        let mut approval_id2 = None;
        for _ in 0..40 {
            let pending = rt.db.list_approvals(true).unwrap();
            if let Some(a) = pending.first() {
                approval_id2 = Some(a.id.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        let aid2 = approval_id2.expect("second approval should be created");
        rt.resolve_approval(&aid2, true, "once", None)
            .await
            .expect("approve approval");

        let (ok2, text2, err2) = approve_task.await.expect("join approve task");
        assert!(ok2, "expected approval execution to succeed, got: {text2}");
        assert!(err2.is_none());
        assert!(
            rt.mcp_store.get("time").unwrap().enabled,
            "time MCP should be enabled after approval"
        );
        let thread = rt.db.get_thread(&ctx.thread_id).unwrap().unwrap();
        assert!(thread.enabled_mcp_servers.iter().any(|m| m == "time"));
    }

    #[tokio::test]
    async fn teams_notification_tool_gates_approval_and_posts_adaptive_card() {
        use axum::{routing::post, Json, Router};
        use tokio::sync::Mutex as TokioMutex;

        let (_dir, rt, ctx) = make_test_runtime();

        // 1. Approval gating is enforced by default
        let reason = app_tool_approval_reason(
            &rt,
            &ctx,
            "jarvis_send_teams_notification",
            &json!({
                "title": "Deploy Ready",
                "summary": "Release v1.2 passed all checks."
            }),
        )
        .expect("Teams notification must require approval by default");
        assert!(reason.contains("Deploy Ready"));
        assert!(reason.contains("Release v1.2"));

        // 2. Unconfigured webhook returns a clear actionable error
        let err = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_send_teams_notification",
            &json!({
                "title": "Deploy Ready",
                "summary": "Release v1.2 passed all checks."
            }),
        )
        .await
        .expect_err("should fail cleanly when TEAMS_WEBHOOK_URL is not configured");
        assert!(err.to_string().contains("TEAMS_WEBHOOK_URL"));

        // 3. Spin up a local mock Teams webhook receiver
        let captured: Arc<TokioMutex<Option<Value>>> = Arc::new(TokioMutex::new(None));
        let captured_clone = Arc::clone(&captured);
        let app = Router::new().route(
            "/webhook",
            post(move |Json(payload): Json<Value>| {
                let captured = Arc::clone(&captured_clone);
                async move {
                    *captured.lock().await = Some(payload);
                    axum::http::StatusCode::OK
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock webhook listener");
        let addr = listener.local_addr().expect("mock webhook addr");
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let webhook_url = format!("http://{addr}/webhook");
        rt.secrets
            .set_secret("TEAMS_WEBHOOK_URL", &webhook_url, "notifications", "test webhook")
            .expect("store test webhook in secret store");

        // 4. jarvis_system_status reports teams_webhook_configured = true without leaking URL
        let status = execute_app_tool(&rt, &ctx, "jarvis_system_status", &json!({}))
            .await
            .expect("system status");
        assert_eq!(status["notifications"]["teams_webhook_configured"], true);
        assert!(!status.to_string().contains(&webhook_url));

        // 5. Executing jarvis_send_teams_notification posts an Adaptive Card v1.4 payload
        let out = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_send_teams_notification",
            &json!({
                "title": "Deploy Ready",
                "summary": "Release v1.2 passed all checks.",
                "severity": "success",
                "facts": [
                    { "title": "Env", "value": "Staging" }
                ]
            }),
        )
        .await
        .expect("send teams notification should succeed");

        assert_eq!(out["sent"], true);
        assert_eq!(out["format"], "adaptive_card");
        assert!(!out.to_string().contains(&webhook_url));

        let posted = captured
            .lock()
            .await
            .clone()
            .expect("mock webhook should have received payload");
        let card = &posted["attachments"][0]["content"];
        assert_eq!(card["type"], "AdaptiveCard");
        assert_eq!(card["version"], "1.4");
        assert_eq!(card["body"][0]["text"], "Deploy Ready");
        assert_eq!(card["body"][0]["color"], "good");
        assert_eq!(card["body"][1]["text"], "Release v1.2 passed all checks.");
        assert_eq!(card["body"][2]["facts"][0]["title"], "Env");
        assert_eq!(card["body"][2]["facts"][0]["value"], "Staging");
        assert_eq!(card["actions"][0]["type"], "Action.OpenUrl");
        assert!(card["actions"][0]["url"]
            .as_str()
            .unwrap_or("")
            .contains(&ctx.thread_id));

        server_handle.abort();
    }

    #[tokio::test]
    async fn swarm_app_tools_create_add_post_read_and_stop_lifecycle() {
        let (_dir, rt, ctx) = make_test_runtime();

        // 1. Create swarm via native tool
        let created = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_swarm_create",
            &json!({
                "title": "Test Swarm",
                "goal": "Ship parallel modules"
            }),
        )
        .await
        .expect("jarvis_swarm_create");
        let swarm_id = created["swarm"]["id"]
            .as_str()
            .expect("swarm id")
            .to_string();
        assert_eq!(created["swarm"]["title"], "Test Swarm");
        assert_eq!(created["messages"].as_array().unwrap().len(), 1);

        // 2. Add worker with brief (posts #2 mentioning @backend)
        let added = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_swarm_add_worker",
            &json!({
                "swarm_id": swarm_id,
                "roster_name": "Backend",
                "role": "Backend Dev",
                "workspace_mode": "inherit",
                "brief": "Implement API routes"
            }),
        )
        .await
        .expect("jarvis_swarm_add_worker");
        let worker_id = added["worker"]["id"]
            .as_str()
            .expect("worker id")
            .to_string();
        assert_eq!(added["worker"]["roster_name"], "backend");

        // 3. Post message to board
        let posted = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_swarm_post",
            &json!({
                "swarm_id": swarm_id,
                "sender": "coordinator",
                "content": "@backend prioritize tests",
                "kind": "update"
            }),
        )
        .await
        .expect("jarvis_swarm_post");
        assert!(posted["message"]["seq"].as_i64().unwrap() >= 3);

        // 4. Read board
        let board = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_swarm_read_board",
            &json!({
                "swarm_id": swarm_id,
                "since_seq": 1
            }),
        )
        .await
        .expect("jarvis_swarm_read_board");
        assert!(board["messages"].as_array().unwrap().len() >= 2);
        assert_eq!(board["swarm"]["workers"].as_array().unwrap().len(), 1);

        // 5. Stop worker
        let stopped = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_swarm_stop_worker",
            &json!({
                "swarm_id": swarm_id,
                "worker_id": worker_id
            }),
        )
        .await
        .expect("jarvis_swarm_stop_worker");
        assert_eq!(stopped["worker"]["status"], "stopped");
    }

    #[tokio::test]
    async fn swarm_read_worker_and_update_status_tools() {
        let (_dir, rt, ctx) = make_test_runtime();

        // Create swarm and add a worker without a brief (avoids spawning dummy harness run)
        let created = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_swarm_create",
            &json!({
                "title": "Deep Inspection Swarm",
                "goal": "Verify worker transcript reading and completion"
            }),
        )
        .await
        .expect("jarvis_swarm_create");
        let swarm_id = created["swarm"]["id"]
            .as_str()
            .expect("swarm id")
            .to_string();

        let worker_thread = rt
            .db
            .create_thread("jarvis", "[Swarm] Deep Inspection · @analyst")
            .expect("worker thread");
        let worker = rt
            .db
            .add_swarm_worker(
                &swarm_id,
                "analyst",
                "jarvis",
                "Code Analyst",
                None,
                "inherit",
                None,
                &worker_thread.id,
            )
            .expect("add worker");

        // Populate worker thread with tool call + reasoned assistant reply
        rt.db
            .append_message(
                &worker.thread_id,
                "tool",
                "read 120 lines",
                Some("read_file".to_string()),
                Some(json!({ "path": "crates/jarvisd/src/swarm.rs", "success": true })),
            )
            .expect("append tool msg");
        rt.db
            .append_message_with_agent(
                &worker.thread_id,
                "assistant",
                "[done] Verified all swarm invariants.",
                Some("jarvis".to_string()),
                Some("Checked DB schema and wakeup flow.".to_string()),
                None,
                None,
            )
            .expect("append assistant msg");

        // Read worker using leading '@' roster name
        let inspected = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_swarm_read_worker",
            &json!({
                "swarm_id": swarm_id,
                "worker": "@analyst",
                "limit": 20
            }),
        )
        .await
        .expect("jarvis_swarm_read_worker");

        assert_eq!(inspected["worker"]["roster_name"], "analyst");
        assert_eq!(inspected["worker"]["role"], "Code Analyst");
        assert_eq!(inspected["worker"]["thread_id"], worker.thread_id);
        let msgs = inspected["messages"].as_array().expect("messages array");
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0]["role"], "tool");
        assert_eq!(msgs[0]["tool_calls"][0]["tool_name"], "read_file");
        assert_eq!(msgs[1]["role"], "assistant");
        assert_eq!(msgs[1]["content"], "[done] Verified all swarm invariants.");
        assert_eq!(
            msgs[1]["reasoning_text"],
            "Checked DB schema and wakeup flow."
        );

        // Transition swarm status to completed
        let updated = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_swarm_update_status",
            &json!({
                "swarm_id": swarm_id,
                "status": "completed"
            }),
        )
        .await
        .expect("jarvis_swarm_update_status");
        assert_eq!(updated["swarm"]["status"], "completed");

        // Verify tool visibility: jarvis gets all swarm tools; specialist workers get read-only ones
        let jarvis_agent = rt.get_agent("jarvis").expect("jarvis agent");
        let jarvis_specs = harness_specs_for_agent(&jarvis_agent);
        let jarvis_tools: Vec<String> = jarvis_specs.iter().map(|s| s.name.clone()).collect();
        assert!(jarvis_tools.iter().any(|t| t == "jarvis_swarm_read_worker"));
        assert!(jarvis_tools.iter().any(|t| t == "jarvis_swarm_update_status"));
        assert!(jarvis_tools.iter().any(|t| t == "jarvis_swarm_worktree_diff"));
        assert!(jarvis_tools.iter().any(|t| t == "jarvis_swarm_merge_worktree"));
        assert!(jarvis_tools.iter().any(|t| t == "jarvis_swarm_set_worker_model"));
        let merge_spec = jarvis_specs
            .iter()
            .find(|s| s.name == "jarvis_swarm_merge_worktree")
            .expect("merge spec");
        assert!(!merge_spec.skip_permission, "merge tool must require permission");

        // Switch worker model via native tool
        let switched = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_swarm_set_worker_model",
            &json!({
                "swarm_id": swarm_id,
                "worker": "@analyst",
                "model": "claude-sonnet-4.5",
                "reason": "better code review"
            }),
        )
        .await
        .expect("jarvis_swarm_set_worker_model");
        assert_eq!(switched["worker"]["model"], "claude-sonnet-4.5");

        let mut worker_agent = jarvis_agent.clone();
        worker_agent.meta.id = "specialist-reviewer".to_string();
        worker_agent.meta.tools.clear();
        let worker_tools: Vec<String> = harness_specs_for_agent(&worker_agent)
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(worker_tools.iter().any(|t| t == "jarvis_swarm_read_worker"));
        assert!(worker_tools.iter().any(|t| t == "jarvis_swarm_worktree_diff"));
        assert!(!worker_tools.iter().any(|t| t == "jarvis_swarm_update_status"));
        assert!(!worker_tools.iter().any(|t| t == "jarvis_swarm_merge_worktree"));
        assert!(!worker_tools.iter().any(|t| t == "jarvis_swarm_set_worker_model"));
    }

    #[tokio::test]
    async fn task_tools_lifecycle_and_visibility() {
        let (_dir, rt, ctx) = make_test_runtime();

        // Bulk create via jarvis_create_tasks
        let created = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_create_tasks",
            &json!({
                "tasks": [
                    {
                        "title": "Finalize Q4 budget",
                        "priority": "high",
                        "due_at": "2026-12-25",
                        "project": "Finance",
                        "tags": ["budget"]
                    },
                    {
                        "title": "Buy coffee beans",
                        "priority": "low"
                    }
                ]
            }),
        )
        .await
        .expect("bulk jarvis_create_tasks");
        assert_eq!(created["count"], 2);
        assert_eq!(created["created"][0]["source_thread_id"], ctx.thread_id);

        // Single-task shorthand
        let single = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_create_tasks",
            &json!({
                "title": "Call dentist",
                "priority": "medium"
            }),
        )
        .await
        .expect("single jarvis_create_tasks");
        assert_eq!(single["count"], 1);

        // List tasks
        let listed = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_list_tasks",
            &json!({ "status": "open" }),
        )
        .await
        .expect("jarvis_list_tasks");
        assert_eq!(listed["summary"]["open"], 3);
        assert_eq!(listed["summary"]["no_due_date"], 2);
        assert_eq!(listed["tasks"].as_array().unwrap().len(), 3);

        // Update by title substring (snooze + mark in_progress)
        let updated = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_update_task",
            &json!({
                "id_or_title": "Q4 budget",
                "status": "in_progress",
                "snooze_minutes": 45
            }),
        )
        .await
        .expect("jarvis_update_task");
        assert_eq!(updated["task"]["status"], "in_progress");
        assert!(updated["task"]["remind_at"].is_string());

        // Delete by title
        let deleted = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_delete_task",
            &json!({ "id_or_title": "Buy coffee beans" }),
        )
        .await
        .expect("jarvis_delete_task");
        assert_eq!(deleted["deleted"], true);

        let after_delete = execute_app_tool(&rt, &ctx, "jarvis_list_tasks", &json!({}))
            .await
            .expect("list after delete");
        assert_eq!(after_delete["summary"]["open"], 2);

        // Verify tool visibility: jarvis gets all 4; specialists get jarvis_list_tasks
        let jarvis_agent = rt.get_agent("jarvis").expect("jarvis");
        let jarvis_tools: Vec<String> = harness_specs_for_agent(&jarvis_agent)
            .into_iter()
            .map(|s| s.name)
            .collect();
        for name in [
            "jarvis_create_tasks",
            "jarvis_list_tasks",
            "jarvis_update_task",
            "jarvis_delete_task",
        ] {
            assert!(jarvis_tools.iter().any(|t| t == name), "missing {name}");
        }

        let mut specialist = jarvis_agent.clone();
        specialist.meta.id = "daily-briefing".to_string();
        specialist.meta.tools.clear();
        let specialist_tools: Vec<String> = harness_specs_for_agent(&specialist)
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(specialist_tools.iter().any(|t| t == "jarvis_list_tasks"));
        assert!(!specialist_tools.iter().any(|t| t == "jarvis_delete_task"));
    }

    #[tokio::test]
    async fn emit_event_validates_topics_matches_subscribers_and_enforces_hops() {
        let (_dir, rt, ctx) = make_test_runtime();

        // Tool is exposed to both jarvis and specialist agents
        let jarvis_agent = rt.get_agent("jarvis").expect("jarvis");
        assert!(harness_specs_for_agent(&jarvis_agent)
            .iter()
            .any(|s| s.name == "jarvis_emit_event" && s.skip_permission));
        let mut specialist = jarvis_agent.clone();
        specialist.meta.id = "watcher".to_string();
        specialist.meta.tools.clear();
        assert!(harness_specs_for_agent(&specialist)
            .iter()
            .any(|s| s.name == "jarvis_emit_event"));

        // Register downstream subscriber + disabled subscriber
        let _ = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_upsert_automation",
            &json!({
                "id": "oncall-responder",
                "name": "OnCall Responder",
                "description": "Handles prod alerts",
                "instructions": "Investigate prod alerts",
                "triggers": [{ "type": "event", "topic": "alert.prod.*" }],
                "enabled": true
            }),
        )
        .await
        .expect("create oncall-responder");

        let _ = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_upsert_automation",
            &json!({
                "id": "paused-responder",
                "name": "Paused Responder",
                "description": "Disabled subscriber",
                "instructions": "Should not match",
                "triggers": [{ "type": "event", "topic": "alert.**" }],
                "enabled": false
            }),
        )
        .await
        .expect("create paused-responder");

        // Valid custom event emits and returns matched_agents
        let emitted = execute_app_tool(
            &rt,
            &ctx,
            "jarvis_emit_event",
            &json!({
                "topic": " Alert.Prod.Anomaly ",
                "summary": "p99 latency spiked above 2s",
                "external_id": "inc-404",
                "payload": { "severity": "sev1" }
            }),
        )
        .await
        .expect("emit custom event");
        assert_eq!(emitted["emitted"], true);
        assert_eq!(emitted["topic"], "alert.prod.anomaly");
        assert_eq!(emitted["matched_agents"], json!(["oncall-responder"]));
        let event_id = emitted["event_id"].as_str().expect("event_id");

        let stored = rt
            .db
            .list_events(20)
            .expect("list events")
            .into_iter()
            .find(|e| e.id == event_id)
            .expect("persisted event");
        assert_eq!(stored.topic, "alert.prod.anomaly");
        assert_eq!(stored.payload["severity"], "sev1");
        assert_eq!(stored.payload["external_id"], "inc-404");
        assert_eq!(stored.payload["summary"], "p99 latency spiked above 2s");

        // Reject reserved internal prefixes
        for bad_topic in [
            "control_plane.foo",
            "swarm.x",
            "task.created",
            "agent.coder.completed",
            "thread.updated",
            "approval.requested",
            "clarification.asked",
            "bad topic!",
            "..leading",
        ] {
            let err = execute_app_tool(
                &rt,
                &ctx,
                "jarvis_emit_event",
                &json!({ "topic": bad_topic }),
            )
            .await
            .expect_err(&format!("expected error for `{bad_topic}`"));
            assert!(
                !err.to_string().is_empty(),
                "error message should not be empty for `{bad_topic}`"
            );
        }

        // Enforce max_event_hops guardrail
        let mut hop_ctx = ctx.clone();
        hop_ctx.correlation.hop_count = rt.guardrails_config().max_event_hops;
        let hop_err = execute_app_tool(
            &rt,
            &hop_ctx,
            "jarvis_emit_event",
            &json!({ "topic": "alert.prod.loop" }),
        )
        .await
        .expect_err("hop limit must be enforced");
        assert!(hop_err.to_string().contains("max_event_hops"));
    }
}
