use super::{
    emit_ui_refresh, is_active_run_status, opt_bool, opt_str, opt_string_map, opt_string_vec, spec,
};
use crate::harness::HarnessCustomToolSpec;
use crate::mcp_store::probe_mcp_server;
use crate::state::{AgentRuntime, AppToolCallContext};
use anyhow::{anyhow, Result};
use jarvis_core::config::McpServerConfig;
use jarvis_core::{
    ApprovalStatus, BusEvent, EventKind, RunStatus, TriggerSpec, UpdateThreadRequest,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub(crate) fn system_specs() -> Vec<HarnessCustomToolSpec> {
    vec![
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
    ]
}

pub(crate) fn mcp_specs() -> Vec<HarnessCustomToolSpec> {
    vec![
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
    ]
}

pub(crate) fn notification_specs() -> Vec<HarnessCustomToolSpec> {
    vec![spec(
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
    )]
}

pub(crate) fn event_specs() -> Vec<HarnessCustomToolSpec> {
    vec![spec(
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
    )]
}

pub(crate) async fn tool_system_status(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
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
    let active_missions = rt.db.list_active_missions(50).map(|m| m.len()).unwrap_or(0);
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
            "active_missions": active_missions,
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
            "{} agents ({} automations enabled), {} active runs, {} active missions, {} running subagents, {} pending approvals",
            agents.len(),
            enabled_automations,
            active_runs.len(),
            active_missions,
            running_subagents,
            pending_approvals
        ),
    }))
}

pub(crate) fn tool_select_provider(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let provider = opt_str(args, "provider").ok_or_else(|| anyhow!("`provider` is required"))?;
    let model = opt_str(args, "model").map(|s| s.to_string());
    let status = rt.providers.set_active(provider, model)?;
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

fn redact_mcp_api_json(mut val: Value, enabled_on_thread: bool) -> Value {
    if let Some(obj) = val.as_object_mut() {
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

pub(crate) fn tool_list_mcps(rt: &Arc<AgentRuntime>, ctx: &AppToolCallContext) -> Result<Value> {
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

pub(crate) fn sync_mcp_on_thread(
    rt: &AgentRuntime,
    thread_id: &str,
    name: &str,
    attach: bool,
) -> Result<Vec<String>> {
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

pub(crate) async fn tool_manage_mcp(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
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
                thread_mcps = Some(sync_mcp_on_thread(
                    rt,
                    &ctx.thread_id,
                    &added.name,
                    added.enabled,
                )?);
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
            let enabled = opt_bool(args, "enabled")
                .ok_or_else(|| anyhow!("`enabled` boolean is required for toggle"))?;
            let updated = rt
                .toggle_mcp_server(name, enabled)?
                .ok_or_else(|| anyhow!("MCP server `{name}` not found"))?;
            let mut thread_mcps = None;
            if apply_thread {
                thread_mcps = Some(sync_mcp_on_thread(rt, &ctx.thread_id, &updated.name, enabled)?);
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

pub(crate) fn tool_delete_mcp(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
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

pub(crate) async fn tool_send_teams_notification(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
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
        Some(jarvis_core::build_action_url(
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

const RESERVED_CUSTOM_EVENT_PREFIXES: &[&str] = &[
    "control_plane.",
    "swarm.",
    "task.",
    "agent.",
    "thread.",
    "approval.",
    "clarification.",
];

pub(crate) fn tool_emit_event(
    rt: &AgentRuntime,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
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
            if !agent.meta.enabled
                || agent.meta.archived
                || agent.meta.draft
                || agent.meta.id == ctx.agent_id
            {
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
