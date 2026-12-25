mod continuity;
mod integrations;
mod memory_kb;
mod missions;
mod swarm;
mod tasks;
mod threads;
mod workforce;

#[cfg(test)]
mod tests;

use crate::harness::HarnessCustomToolSpec;
use crate::policy::{evaluate_control_plane_gate, PolicyEvalContext};
use crate::runtime::AgentRuntime;
use crate::workforce::{resolve_for_agent, READ_AND_MEMORY_APP_TOOLS};
use anyhow::{anyhow, Result};
use jarvis_core::{
    AgentDefinition, AgentFrontmatter, AgentPermissions, AutonomyTier, BusEvent,
    CorrelationContext, EventKind, MissionBudget, RunStatus, TriggerSpec,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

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
                let allowed = spec.allowed_app_tools.contains(&t.name)
                    || t.name == "jarvis_continuity_recall"
                    || t.name == "jarvis_continuity_state"
                    || t.name == "jarvis_ask_user_choices"
                    || t.name == "jarvis_browser_open"
                    || t.name == "jarvis_browser_screenshot"
                    || t.name == "jarvis_show_image"
                    || t.name == "jarvis_browser_request_handoff"
                    || (t.name == "jarvis_mission_record_deliverable"
                        && spec.allowed_app_tools.contains("jarvis_mission_add_deliverable"));
                allowed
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

/// Returns all Jarvis native control-plane & memory/KB tool specs available to the given agent.
/// - The primary `jarvis` assistant receives the full Jarvis app control-plane suite.
/// - Specialist agents & automations receive Memory/KB tools + read-only observability & mission
///   reporting tools (plus any additional `jarvis_*` tools explicitly listed in their AGENT.md `tools`).
pub fn harness_specs_for_agent(agent: &AgentDefinition) -> Vec<HarnessCustomToolSpec> {
    let all = all_app_tool_specs();
    if agent.meta.id == "jarvis" {
        return all;
    }
    all.into_iter()
        .filter(|spec| {
            READ_AND_MEMORY_APP_TOOLS.contains(&spec.name.as_str())
                || matches!(
                    spec.name.as_str(),
                    "jarvis_continuity_recall"
                        | "jarvis_continuity_state"
                        | "jarvis_mission_record_deliverable"
                        | "jarvis_workforce_list_templates"
                        | "jarvis_ask_user_choices"
                        | "jarvis_browser_open"
                        | "jarvis_browser_screenshot"
                        | "jarvis_show_image"
                        | "jarvis_browser_request_handoff"
                )
                || agent.meta.tools.iter().any(|t| {
                    t == &spec.name
                        || t == "*"
                        || (spec.name == "jarvis_send_teams_notification"
                            && t == "teams_post_message")
                        || (spec.name == "jarvis_mission_record_deliverable"
                            && t == "jarvis_mission_add_deliverable")
                })
        })
        .collect()
}

/// Evaluates whether a Jarvis control-plane app tool call requires explicit human approval
/// before execution by delegating cleanly to `crate::policy::control_plane::evaluate_control_plane_gate`.
/// Enforced directly inside `jarvisd` across all thread permission modes (`manual`, `assisted`,
/// and `allow-all`) with zero duplicated gate logic.
#[allow(dead_code)]
pub fn app_tool_approval_reason(
    rt: &AgentRuntime,
    ctx: &AppToolContext,
    tool_name: &str,
    args: &Value,
) -> Option<String> {
    let thread = rt.db.get_thread(&ctx.thread_id).ok().flatten();
    let run = rt.db.get_run(&ctx.run_id).ok().flatten();
    let dry_run = run.as_ref().map(|r| r.dry_run).unwrap_or(false);
    let guardrails = rt.guardrails_config();
    let workdir = thread
        .as_ref()
        .and_then(|t| t.working_directory.as_deref())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(rt.current_default_working_directory()));
    let thread_mcps = thread
        .as_ref()
        .map(|t| t.enabled_mcp_servers.as_slice())
        .unwrap_or(&[]);

    let fallback_agent = AgentDefinition {
        meta: AgentFrontmatter {
            id: ctx.agent_id.clone(),
            name: ctx.agent_id.clone(),
            version: "1.0.0".to_string(),
            description: String::new(),
            enabled: true,
            provider: None,
            model: None,
            working_directory: None,
            permission_mode: None,
            agent_mode: None,
            fresh_thread_per_run: None,
            max_steps: 10,
            triggers: vec![TriggerSpec::Manual],
            mcp_servers: Vec::new(),
            tools: Vec::new(),
            permissions: AgentPermissions::default(),
            archived: false,
            archived_at: None,
            archetype: None,
            autonomy_tier: Some(AutonomyTier::Recommend),
            default_budget: None,
            memory_scope: None,
            tags: Vec::new(),
            draft: false,
            last_dry_run_at: None,
            last_dry_run_passed: None,
        },
        instructions: String::new(),
        source_path: PathBuf::new(),
    };
    let agent = rt.get_agent(&ctx.agent_id).unwrap_or(fallback_agent);
    let subject = resolve_for_agent(
        &agent,
        thread.as_ref().map(|t| t.permission_mode.as_str()),
        None,
        thread_mcps,
        &rt.default_enabled_mcp_names(),
        workdir,
        &guardrails.default_mission_budget,
        rt.memory_config().proactive_wiki_recall,
        dry_run,
    );

    let eval_ctx = PolicyEvalContext {
        thread_id: ctx.thread_id.clone(),
        run_id: ctx.run_id.clone(),
        mission_id: thread.and_then(|t| t.mission_id),
        default_mission_budget: guardrails.default_mission_budget.clone(),
        budgets_enabled: guardrails.budgets_enabled,
    };

    // Normalize tool aliases & enrich preset-only mission budgets / drafted specialist tiers
    // before calling the single authoritative control-plane policy gate.
    let canonical_tool = match tool_name {
        "jarvis_workforce_activate_specialist" => "jarvis_activate_specialist",
        other => other,
    };

    let mut effective_args = args.clone();
    if canonical_tool == "jarvis_mission_create" && effective_args.get("budget").is_none() {
        if let Some(profile) = opt_str(args, "budget_profile") {
            if let Some(preset) = MissionBudget::preset(profile) {
                if let (Some(obj), Ok(val)) = (
                    effective_args.as_object_mut(),
                    serde_json::to_value(preset),
                ) {
                    obj.insert("budget".to_string(), val);
                }
            }
        }
    } else if canonical_tool == "jarvis_activate_specialist" {
        let has_override = opt_str(args, "autonomy_tier_override")
            .or_else(|| opt_str(args, "autonomy_tier"))
            .is_some();
        if !has_override {
            if let Some(spec_id) = opt_str(args, "id").or_else(|| opt_str(args, "specialist_id")) {
                if let Ok(def) = rt.get_agent(&sanitize_agent_id(spec_id)) {
                    if def.resolved_autonomy_tier() == AutonomyTier::Execute {
                        if let Some(obj) = effective_args.as_object_mut() {
                            obj.insert("autonomy_tier".to_string(), json!("execute"));
                            obj.entry("id".to_string())
                                .or_insert_with(|| json!(def.meta.id));
                        }
                    }
                }
            }
        }
    }

    evaluate_control_plane_gate(
        &rt.db,
        &rt.mcp_store,
        &subject,
        &eval_ctx,
        canonical_tool,
        &effective_args,
    )
    .map(|(reason, _, _)| reason)
}

pub fn all_app_tool_specs() -> Vec<HarnessCustomToolSpec> {
    let mut specs = Vec::new();
    specs.extend(integrations::system_specs());
    specs.extend(threads::thread_specs());
    specs.extend(workforce::specs());
    specs.extend(threads::observability_specs());
    specs.extend(integrations::mcp_specs());
    specs.extend(memory_kb::specs());
    specs.extend(continuity::continuity_specs());
    specs.extend(integrations::notification_specs());
    specs.extend(missions::specs());
    specs.extend(swarm::specs());
    specs.extend(tasks::specs());
    specs.extend(integrations::event_specs());
    specs
}

pub async fn execute_app_tool(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolContext,
    tool_name: &str,
    args: &Value,
) -> Result<Value> {
    match tool_name {
        // System, MCPs, Notifications, Events
        "jarvis_system_status" => integrations::tool_system_status(rt, ctx, args).await,
        "jarvis_select_provider" => integrations::tool_select_provider(rt, ctx, args),
        "jarvis_list_mcps" => integrations::tool_list_mcps(rt, ctx),
        "jarvis_manage_mcp" => integrations::tool_manage_mcp(rt, ctx, args).await,
        "jarvis_delete_mcp" => integrations::tool_delete_mcp(rt, ctx, args),
        "jarvis_send_teams_notification" => {
            integrations::tool_send_teams_notification(rt, ctx, args).await
        }
        "jarvis_emit_event" => integrations::tool_emit_event(rt, ctx, args),

        // Threads, Subagents, Traces, Runs & Pending Gates
        "jarvis_list_threads" => threads::tool_list_threads(rt, ctx, args),
        "jarvis_get_thread_messages" => threads::tool_get_thread_messages(rt, args),
        "jarvis_manage_thread" => threads::tool_manage_thread(rt, ctx, args).await,
        "jarvis_delete_thread" => threads::tool_delete_thread(rt, ctx, args).await,
        "jarvis_ask_user_choices" => threads::tool_ask_user_choices(rt, ctx, args).await,
        "jarvis_browser_open" => threads::tool_browser_open(rt, ctx, args).await,
        "jarvis_browser_screenshot" => threads::tool_browser_screenshot(rt, ctx, args).await,
        "jarvis_show_image" => threads::tool_show_image(rt, ctx, args),
        "jarvis_browser_request_handoff" => {
            threads::tool_browser_request_handoff(rt, ctx, args).await
        }
        "jarvis_list_subagents" => threads::tool_list_subagents(rt, args),
        "jarvis_review_traces" => threads::tool_review_traces(rt, args),
        "jarvis_manage_run" => threads::tool_manage_run(rt, ctx, args).await,
        "jarvis_list_pending_gates" => threads::tool_list_pending_gates(rt, args),

        // Workforce, Specialists & Automations
        "jarvis_list_agents" => workforce::tool_list_agents(rt, args),
        "jarvis_get_automation" => workforce::tool_get_automation(rt, args),
        "jarvis_upsert_automation" => workforce::tool_upsert_automation(rt, ctx, args),
        "jarvis_toggle_automation" => workforce::tool_toggle_automation(rt, ctx, args),
        "jarvis_archive_automation" => workforce::tool_archive_automation(rt, args),
        "jarvis_trigger_agent" => workforce::tool_trigger_agent(rt, ctx, args).await,
        "jarvis_delete_automation" => workforce::tool_delete_automation(rt, ctx, args),
        "jarvis_workforce_list_templates" => workforce::tool_workforce_list_templates(),
        "jarvis_workforce_draft_specialist" => {
            workforce::tool_workforce_draft_specialist(rt, ctx, args)
        }
        "jarvis_workforce_dry_run_specialist" => {
            workforce::tool_workforce_dry_run_specialist(rt, ctx, args).await
        }
        "jarvis_workforce_activate_specialist" | "jarvis_activate_specialist" => {
            workforce::tool_workforce_activate_specialist(rt, ctx, args)
        }

        // Memory & Personal Knowledge Base (LLM Wiki + Playbooks)
        "jarvis_memory_search" => memory_kb::tool_memory_search(rt, args),
        "jarvis_memory_save" => memory_kb::tool_memory_save(rt, ctx, args).await,
        "jarvis_memory_delete" => memory_kb::tool_memory_delete(rt, ctx, args),
        "jarvis_kb_overview" => memory_kb::tool_kb_overview(rt, args),
        "jarvis_kb_read" => memory_kb::tool_kb_read(rt, args),
        "jarvis_kb_write" => memory_kb::tool_kb_write(rt, ctx, args),
        "jarvis_kb_ingest" => memory_kb::tool_kb_ingest(rt, ctx, args),
        "jarvis_kb_lint" => memory_kb::tool_kb_lint(rt),
        "jarvis_kb_delete" => memory_kb::tool_kb_delete(rt, ctx, args),

        // Continuity Engine (Typed Long-Term Memory & Open Loops)
        "jarvis_continuity_recall" => continuity::tool_continuity_recall(rt, args).await,
        "jarvis_continuity_remember" => continuity::tool_continuity_remember(rt, ctx, args).await,
        "jarvis_continuity_close_loop" => continuity::tool_continuity_close_loop(rt, ctx, args).await,
        "jarvis_continuity_state" => continuity::tool_continuity_state(rt, args).await,

        // Missions Control Plane (Phase 2)
        "jarvis_mission_create" => {
            // Preserve parent chat thread linkage in metadata so mission status briefs and
            // choice prompts naturally bubble back to the user's Main Stream / Chat thread.
            let mut enriched = args.clone();
            if !ctx.thread_id.trim().is_empty() {
                if let Some(root) = enriched.as_object_mut() {
                    let meta = root
                        .entry("metadata".to_string())
                        .or_insert_with(|| json!({}));
                    if let Some(meta_obj) = meta.as_object_mut() {
                        meta_obj
                            .entry("parent_thread_id".to_string())
                            .or_insert_with(|| json!(ctx.thread_id));
                    }
                }
            }
            missions::tool_mission_create(rt, ctx, &enriched).await
        }
        "jarvis_mission_get" => missions::tool_mission_get(rt, args),
        "jarvis_mission_list" => missions::tool_mission_list(rt, args),
        "jarvis_mission_resume" => missions::tool_mission_resume(rt, ctx, args).await,
        "jarvis_mission_cancel" => missions::tool_mission_cancel(rt, ctx, args).await,
        "jarvis_mission_complete" => missions::tool_mission_complete(rt, ctx, args).await,
        "jarvis_mission_record_deliverable" | "jarvis_mission_add_deliverable" => {
            missions::tool_mission_record_deliverable(rt, ctx, args)
        }

        // Multi-Agent Swarm Orchestration
        "jarvis_swarm_create" => swarm::tool_swarm_create(rt, ctx, args).await,
        "jarvis_swarm_add_worker" => swarm::tool_swarm_add_worker(rt, args).await,
        "jarvis_swarm_post" => swarm::tool_swarm_post(rt, args).await,
        "jarvis_swarm_read_board" => swarm::tool_swarm_read_board(rt, args),
        "jarvis_swarm_read_worker" => swarm::tool_swarm_read_worker(rt, args),
        "jarvis_swarm_update_status" => swarm::tool_swarm_update_status(rt, args).await,
        "jarvis_swarm_stop_worker" => swarm::tool_swarm_stop_worker(rt, args).await,
        "jarvis_swarm_stop_swarm" => swarm::tool_swarm_stop_swarm(rt, args).await,
        "jarvis_swarm_retry_worker" => swarm::tool_swarm_retry_worker(rt, args).await,
        "jarvis_swarm_worktree_diff" => swarm::tool_swarm_worktree_diff(rt, args),
        "jarvis_swarm_merge_worktree" => swarm::tool_swarm_merge_worktree(rt, args).await,
        "jarvis_swarm_set_worker_model" => swarm::tool_swarm_set_worker_model(rt, args).await,

        // Native Tasks & Smart Reminders
        "jarvis_create_tasks" => tasks::tool_create_tasks(rt, ctx, args),
        "jarvis_list_tasks" => tasks::tool_list_tasks(rt, args),
        "jarvis_update_task" => tasks::tool_update_task(rt, ctx, args),
        "jarvis_delete_task" => tasks::tool_delete_task(rt, ctx, args),

        other => Err(anyhow!("unknown Jarvis app tool `{other}`")),
    }
}

// ---------------------------------------------------------------------------
// Shared Helpers
// ---------------------------------------------------------------------------

pub(crate) fn spec(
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

pub(crate) fn emit_ui_refresh(
    rt: &AgentRuntime,
    ctx: &AppToolContext,
    topic: &str,
    payload: Value,
) {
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

pub(crate) fn is_active_run_status(status: &RunStatus) -> bool {
    matches!(
        status,
        RunStatus::Running
            | RunStatus::WaitingApproval
            | RunStatus::WaitingInput
            | RunStatus::WaitingAuth
    )
}

pub(crate) fn opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(crate) fn opt_bool(args: &Value, key: &str) -> Option<bool> {
    args.get(key).and_then(|v| v.as_bool())
}

pub(crate) fn opt_usize(args: &Value, key: &str) -> Option<usize> {
    args.get(key).and_then(|v| v.as_u64()).map(|n| n as usize)
}

pub(crate) fn opt_string_vec(args: &Value, key: &str) -> Option<Vec<String>> {
    args.get(key).and_then(|v| v.as_array()).map(|arr| {
        arr.iter()
            .filter_map(|item| item.as_str().map(str::trim).filter(|s| !s.is_empty()))
            .map(|s| s.to_string())
            .collect()
    })
}

pub(crate) fn opt_string_map(args: &Value, key: &str) -> Option<HashMap<String, String>> {
    args.get(key).and_then(|v| v.as_object()).map(|obj| {
        obj.iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
            .collect()
    })
}

pub(crate) fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars).collect();
        format!("{head}…")
    }
}

pub(crate) fn sanitize_agent_id(raw: &str) -> String {
    raw.trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_' || *c == '-')
        .collect()
}

pub(crate) fn slugify_automation_id(input: &str) -> String {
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

pub(crate) fn normalize_permission_mode(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "allow-all" | "allow_all" | "autopilot" => "allow-all".to_string(),
        "assisted" => "assisted".to_string(),
        _ => "manual".to_string(),
    }
}

pub(crate) fn normalize_agent_mode(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "plan" => "plan".to_string(),
        "interactive" => "interactive".to_string(),
        _ => "autopilot".to_string(),
    }
}
