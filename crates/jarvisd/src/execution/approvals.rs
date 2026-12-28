use crate::browser::ControlWaitOutcome;
use crate::execution::derive_memory_slug;
use crate::policy::{
    classify_app_tool_with_workspace, PolicyCallSource, PolicyEvalContext, PolicyRequest,
    SINGLE_USE_APPROVAL_NOTE_PREFIX,
};
use crate::state::{
    AgentRuntime, AppToolApprovalDecision, AppToolCallContext, ApprovalWakeup, BudgetSignal,
    PendingHarnessApproval,
};
use crate::workforce::resolve_for_agent;
use anyhow::{anyhow, Result};
use chrono::{Duration as ChronoDuration, Utc};
use jarvis_core::{
    ActionCategory, ApprovalDecisionRequest, ApprovalRecord, BusEvent, ClarificationRecord,
    ContinuitySignal, CorrelationContext, CreateStandingRuleRequest, EventKind, PolicyDecision,
    RiskLevel, RunStatus,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;
use tracing::{error, info, warn};

const HUMAN_CONTROL_WAIT_TIMEOUT_SECS: u64 = 300;

/// Returns `true` when `tool_name` belongs to Playwright or browser automation tools
/// (excluding Jarvis's own `jarvis_browser_request_handoff` control-plane tool).
pub(crate) fn is_playwright_or_browser_tool(tool_name: &str) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    let normalized = lower.strip_prefix("tool.").unwrap_or(&lower);
    if normalized == "jarvis_browser_request_handoff" {
        return false;
    }
    normalized.starts_with("playwright")
        || normalized.starts_with("browser_")
        || normalized.contains("_browser_")
        || normalized.contains("-browser_")
        || normalized.contains(":browser_")
        || normalized.contains(".browser_")
}

fn short_url_display(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let clean = without_scheme.trim_end_matches('/');
    if clean.chars().count() <= 48 {
        clean.to_string()
    } else {
        let head: String = clean.chars().take(47).collect();
        format!("{head}…")
    }
}

fn arg_preview(args: &Value, keys: &[&str], max_chars: usize) -> Option<String> {
    for key in keys {
        if let Some(s) = args
            .get(*key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if s.chars().count() <= max_chars {
                return Some(s.to_string());
            }
            let head: String = s.chars().take(max_chars.saturating_sub(1)).collect();
            return Some(format!("{head}…"));
        }
    }
    None
}

/// Builds a calm, human-readable action caption + optional URL for the Live Browser Action HUD
/// without leaking typed form values or secrets.
pub(crate) fn format_browser_action_caption(
    tool_name: &str,
    args: &Value,
) -> (String, Option<String>) {
    let lower = tool_name.trim().to_ascii_lowercase();
    let url = args
        .get("url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let label = if lower.contains("navigate") || lower.contains("goto") {
        match url.as_deref() {
            Some(u) => format!("Navigating to {}", short_url_display(u)),
            None => "Navigating page…".to_string(),
        }
    } else if lower.contains("click") {
        match arg_preview(args, &["element", "text", "name", "selector"], 36) {
            Some(target) => format!("Clicking \"{target}\""),
            None => "Clicking element…".to_string(),
        }
    } else if lower.contains("fill") || lower.contains("type") {
        match arg_preview(args, &["element", "field", "name", "selector"], 36) {
            Some(field) => format!("Filling \"{field}\" field…"),
            None => "Filling form field…".to_string(),
        }
    } else if lower.contains("select_option") {
        match arg_preview(args, &["element", "name", "selector"], 36) {
            Some(target) => format!("Selecting option in \"{target}\"…"),
            None => "Selecting dropdown option…".to_string(),
        }
    } else if lower.contains("press_key") || lower.ends_with("_key") {
        match arg_preview(args, &["key"], 20) {
            Some(key) => format!("Pressing {key}"),
            None => "Pressing key…".to_string(),
        }
    } else if lower.contains("hover") {
        match arg_preview(args, &["element", "name", "selector"], 36) {
            Some(target) => format!("Hovering over \"{target}\""),
            None => "Hovering over element…".to_string(),
        }
    } else if lower.contains("drag") {
        "Dragging element…".to_string()
    } else if lower.contains("scroll") || lower.contains("wheel") {
        "Scrolling page…".to_string()
    } else if lower.contains("screenshot") {
        "Capturing screenshot…".to_string()
    } else if lower.contains("snapshot") {
        "Reading page structure…".to_string()
    } else if lower.contains("wait") {
        "Waiting for page…".to_string()
    } else if lower.contains("back") {
        "Going back…".to_string()
    } else if lower.contains("forward") {
        "Going forward…".to_string()
    } else if lower.contains("reload") {
        "Reloading page…".to_string()
    } else if lower.contains("tab") {
        "Managing browser tabs…".to_string()
    } else if lower.contains("upload") {
        "Uploading file…".to_string()
    } else if lower.contains("dialog") {
        "Handling browser dialog…".to_string()
    } else if lower.contains("evaluate") || lower.contains("run_code") {
        "Inspecting page…".to_string()
    } else if lower.contains("console") || lower.contains("network") {
        "Checking browser diagnostics…".to_string()
    } else {
        "Browsing page…".to_string()
    };

    (label, url)
}

fn update_run_preserving_steps(
    db: &crate::db::Database,
    run_id: &str,
    status: RunStatus,
    error: Option<String>,
) {
    let existing_steps = db
        .get_run(run_id)
        .ok()
        .flatten()
        .map(|r| r.steps_taken)
        .unwrap_or(0);
    let _ = db.update_run(run_id, status, existing_steps, error);
}

impl AgentRuntime {
    pub async fn resolve_approval(
        self: &Arc<Self>,
        approval_id: &str,
        approved: bool,
        scope: &str,
        note: Option<String>,
    ) -> Result<ApprovalRecord> {
        let req = ApprovalDecisionRequest {
            approved,
            note,
            scope: Some(scope.to_string()),
            grant_rule: None,
        };
        self.resolve_approval_decision(approval_id, &req).await
    }

    /// Resolve an approval using the full `ApprovalDecisionRequest` (persists standing rules
    /// exactly once when `grant_rule.ttl_hours` or `scope == "standing"` is set, preserving
    /// `ttl_hours` and `resource_pattern`).
    pub async fn resolve_approval_decision(
        self: &Arc<Self>,
        approval_id: &str,
        req: &ApprovalDecisionRequest,
    ) -> Result<ApprovalRecord> {
        let approved = req.approved;
        let note = req.note.clone();
        let harness_scope = req.resolved_scope();
        let effective_scope = req
            .scope
            .as_deref()
            .or_else(|| req.grant_rule.as_ref().and_then(|g| g.scope.as_deref()))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(harness_scope);

        let decided = self
            .db
            .decide_approval(approval_id, approved, note.clone())?
            .ok_or_else(|| anyhow!("approval `{approval_id}` not found or already decided"))?;

        let run = self.db.get_run(&decided.run_id).ok().flatten();
        let mission_id = run
            .as_ref()
            .and_then(|r| r.mission_id.clone())
            .or_else(|| {
                self.db
                    .get_thread(&decided.thread_id)
                    .ok()
                    .flatten()
                    .and_then(|t| t.mission_id)
            });
        let correlation = run
            .map(|r| CorrelationContext {
                correlation_id: r.correlation_id,
                hop_count: r.hop_count,
                causation_event_id: None,
            })
            .unwrap_or_else(CorrelationContext::root);
        let _ = self.bus.publish(
            BusEvent::new(
                format!("approval.{}", decided.id),
                EventKind::ApprovalDecided,
                Some(decided.agent_id.clone()),
                Some(decided.thread_id.clone()),
                Some(decided.run_id.clone()),
                correlation.clone(),
                json!({
                    "approval": decided,
                    "approval_id": decided.id,
                    "approved": approved,
                    "tool_name": decided.tool_name,
                    "note": note,
                }),
            )
            .with_mission_id(mission_id.clone()),
        );

        let created_standing_rule = self
            .policy
            .record_approval_grant(&decided, req)
            .await
            .ok()
            .flatten()
            .is_some();

        // Fire-and-forget Continuity ingestion when the user provides a standing note or rule.
        if self.continuity_config().enabled {
            let clean_note = note
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let is_standing = effective_scope.eq_ignore_ascii_case("standing");
            if clean_note.is_some() || is_standing {
                let continuity = Arc::clone(&self.continuity);
                let default_zone = self.continuity_config().default_zone;
                let workdir = self
                    .db
                    .get_thread(&decided.thread_id)
                    .ok()
                    .flatten()
                    .and_then(|t| t.working_directory);
                let meta = json!({
                    "approval_id": decided.id,
                    "tool_name": decided.tool_name,
                    "approved": approved,
                    "scope": effective_scope,
                    "standing": is_standing,
                    "explicit_human_feedback": true,
                });
                let scope_str =
                    jarvis_core::infer_scope_from_context(workdir.as_deref(), &meta);
                let zone = jarvis_core::infer_zone_from_context(
                    workdir.as_deref(),
                    Some(&scope_str),
                    &default_zone,
                );
                let verdict = if approved { "Approved" } else { "Rejected" };
                let text = match clean_note {
                    Some(n) => format!(
                        "User {} `{}` (scope: {}): {}",
                        verdict.to_ascii_lowercase(),
                        decided.tool_name,
                        effective_scope,
                        n
                    ),
                    None => format!(
                        "User {} standing permission for `{}` (reason: {}).",
                        verdict.to_ascii_lowercase(),
                        decided.tool_name,
                        decided.reason
                    ),
                };
                let signal = ContinuitySignal {
                    event_id: format!("approval:{}", decided.id),
                    source_kind: "approval_decision".to_string(),
                    agent_id: Some(decided.agent_id.clone()),
                    thread_id: Some(decided.thread_id.clone()),
                    run_id: Some(decided.run_id.clone()),
                    mission_id: mission_id.clone(),
                    zone,
                    scope: scope_str,
                    title: Some(format!("{verdict} `{}` ({effective_scope})", decided.tool_name)),
                    text,
                    metadata: meta,
                    occurred_at: Utc::now(),
                };
                tokio::spawn(async move {
                    if let Err(err) = continuity.ingest_signal(signal).await {
                        warn!(%err, "Failed to ingest approval decision continuity signal");
                    }
                });
            }
        }

        // If this approval belongs to a live Copilot SDK harness turn, re-acquire its
        // concurrency permit before resuming execution so `max_concurrent_runs` is strictly honored.
        let harness_pending = self
            .pending_harness_approvals
            .write()
            .ok()
            .and_then(|mut g| g.remove(approval_id));

        if let Some(pending) = harness_pending {
            self.resume_run_permit(&pending.run_id).await;
            update_run_preserving_steps(&self.db, &pending.run_id, RunStatus::Running, None);
            if let Some(ref mid) = mission_id {
                self.budget_signals.emit(
                    mid,
                    BudgetSignal::RunResumedFromHuman {
                        run_id: pending.run_id.clone(),
                    },
                );
            }
            match pending.wakeup {
                ApprovalWakeup::HarnessRpc => {
                    self.harness
                        .respond_permission(approval_id, approved, harness_scope, note)
                        .await?;
                }
                ApprovalWakeup::InProcessTool(tx) => {
                    let _ = tx.send(AppToolApprovalDecision { approved, note });
                }
            }
            return Ok(decided);
        }

        if let Some(ref mid) = mission_id {
            self.budget_signals.emit(
                mid,
                BudgetSignal::RunResumedFromHuman {
                    run_id: decided.run_id.clone(),
                },
            );
        }

        // Durable restart-safe wakeup: if this approval's live RPC handle was lost across a
        // daemon restart, resume the persisted harness session by injecting the human's decision
        // as a follow-up turn.
        if approved && effective_scope.eq_ignore_ascii_case("once") && !created_standing_rule {
            // Record a short-TTL (5-minute) single-use scoped rule for `(agent_id, tool_name, target_resource)`
            // so the restarted turn does not hit an infinite re-approval loop on the exact approved call.
            let target_resource = crate::execution::harness_loop::extract_harness_target_resource(
                &decided.tool_args,
            )
            .or_else(|| {
                decided
                    .tool_args
                    .get("save_path")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            });
            if let Err(err) = self.db.create_standing_rule(&CreateStandingRuleRequest {
                agent_id: Some(decided.agent_id.clone()),
                tool_pattern: decided.tool_name.clone(),
                category: decided.category,
                resource_pattern: target_resource,
                max_risk: decided.risk.unwrap_or(RiskLevel::High),
                enabled: true,
                note: Some(format!(
                    "{SINGLE_USE_APPROVAL_NOTE_PREFIX} Durable restart wakeup grant for approval {}",
                    decided.id
                )),
                ttl_hours: None,
                expires_at: Some(Utc::now() + ChronoDuration::minutes(5)),
            }) {
                warn!(
                    approval_id = %decided.id,
                    %err,
                    "Failed to record short-TTL single-use grant for durable approval wakeup"
                );
            }
        }

        if let Ok(Some(thread)) = self.db.get_thread(&decided.thread_id) {
            let agent = self.get_agent(&decided.agent_id)?;
            let note_suffix = note
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| format!(" Note from user: {s}"))
                .unwrap_or_default();
            let resume_prompt = if approved {
                format!(
                    "Durable approval wakeup (approval `{}`): The user APPROVED the previously paused action `{}` (scope: `{}`).{} Resume and proceed cleanly with this approved decision.",
                    decided.id, decided.tool_name, effective_scope, note_suffix
                )
            } else {
                format!(
                    "Durable approval wakeup (approval `{}`): The user REJECTED the previously paused action `{}`.{} Do NOT execute that action; acknowledge the rejection and summarize any next steps.",
                    decided.id, decided.tool_name, note_suffix
                )
            };
            update_run_preserving_steps(&self.db, &decided.run_id, RunStatus::Completed, None);
            let _ = self.db.append_message(
                &decided.thread_id,
                "user",
                &resume_prompt,
                None,
                None,
            );
            let _ = self.spawn_run(
                agent,
                thread,
                resume_prompt,
                Vec::new(),
                false,
                "approval_resumed".to_string(),
                correlation,
            );
        }

        Ok(decided)
    }
}

/// Extracts an optional browser tab/target ID from tool arguments so per-tab control locks
/// can target a specific tab without blocking sibling tabs or threads.
pub(crate) fn extract_browser_tab_id(args: &Value) -> Option<String> {
    for key in ["tab_id", "target_id", "tabId", "targetId"] {
        if let Some(s) = args
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(s.to_string());
        }
    }
    None
}

impl AgentRuntime {
    /// If a human currently holds control of this thread/tab in the shared browser, pauses cleanly
    /// until they click Hand Back (or timeout expires) so the agent never fights human clicks/typing,
    /// while leaving unrelated threads and tabs free to browse concurrently.
    /// Returns `true` when agent control is available, `false` if waiting timed out.
    pub(crate) async fn wait_if_human_controls_browser(
        self: &Arc<Self>,
        tool_name: &str,
        agent_id: &str,
        thread_id: &str,
        tab_id: Option<&str>,
        run_id: &str,
        mission_id: Option<&str>,
        correlation: &CorrelationContext,
    ) -> bool {
        if !is_playwright_or_browser_tool(tool_name)
            || !self
                .browser
                .is_human_in_control_for(Some(thread_id), tab_id)
        {
            return true;
        }

        let snap = self.browser.record_agent_action_for_thread(
            Some(agent_id.to_string()),
            Some(thread_id.to_string()),
            tool_name.to_string(),
            "Paused — waiting for human hand back…",
            None,
        );
        self.bus.publish_ephemeral(
            BusEvent::new(
                "browser.action",
                EventKind::CustomTopic,
                Some(agent_id.to_string()),
                Some(thread_id.to_string()),
                Some(run_id.to_string()),
                correlation.clone(),
                json!({
                    "tool": snap.tool,
                    "label": snap.label,
                    "url": snap.url,
                    "agent_id": snap.agent_id,
                    "thread_id": thread_id,
                    "tab_id": tab_id,
                    "timestamp_ms": snap.timestamp_ms,
                }),
            )
            .with_mission_id(mission_id.map(str::to_string)),
        );
        info!(
            agent_id = %agent_id,
            thread_id = %thread_id,
            tab_id = ?tab_id,
            tool = %tool_name,
            "Paused browser tool because human is currently driving this thread/tab"
        );

        matches!(
            self.browser
                .wait_for_agent_control_for(
                    Some(thread_id),
                    tab_id,
                    Duration::from_secs(HUMAN_CONTROL_WAIT_TIMEOUT_SECS),
                )
                .await,
            ControlWaitOutcome::HandedBack(_)
        )
    }

    /// Executes a Jarvis control-plane app tool during a live harness turn, enforcing
    /// the unified Layer 3B `PolicyEngine` (replacing legacy hardcoded `app_tool_approval_reason`).
    pub async fn execute_harness_app_tool(
        self: &Arc<Self>,
        ctx: &AppToolCallContext,
        tool_name: &str,
        arguments: &Value,
        step_num: usize,
    ) -> (bool, String, Option<String>) {
        // Respect per-thread/per-tab human-in-control lock before running any browser automation tool
        let browser_tab_id = extract_browser_tab_id(arguments);
        if is_playwright_or_browser_tool(tool_name)
            && self
                .browser
                .is_human_in_control_for(Some(&ctx.thread_id), browser_tab_id.as_deref())
        {
            let resumed = self
                .wait_if_human_controls_browser(
                    tool_name,
                    &ctx.agent_id,
                    &ctx.thread_id,
                    browser_tab_id.as_deref(),
                    &ctx.run_id,
                    ctx.mission_id.as_deref(),
                    &ctx.correlation,
                )
                .await;
            if !resumed {
                let msg = format!(
                    "Timed out waiting for human to hand back browser control before executing `{tool_name}`."
                );
                return (false, msg.clone(), Some(msg));
            }
        }

        let agent_def = self.get_agent(&ctx.agent_id).ok();
        let thread = self.db.get_thread(&ctx.thread_id).ok().flatten();
        let run = self.db.get_run(&ctx.run_id).ok().flatten();
        let dry_run = run.as_ref().map(|r| r.dry_run).unwrap_or(false);
        let guardrails = self.guardrails_config();
        let mission_tier = ctx
            .mission_id
            .as_deref()
            .and_then(|mid| self.db.get_mission(mid).ok().flatten())
            .filter(|m| {
                !matches!(
                    m.status,
                    jarvis_core::MissionStatus::Completed
                        | jarvis_core::MissionStatus::Failed
                        | jarvis_core::MissionStatus::Canceled
                )
            })
            .map(|m| m.autonomy_tier);

        if let Some(ref agent) = agent_def {
            let workdir_str = thread
                .as_ref()
                .and_then(|t| t.working_directory.clone())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| self.current_default_working_directory());
            let spec = if let Some(ref t) = thread {
                self.resolve_capability_spec_for_thread(
                    agent,
                    t,
                    mission_tier,
                    &workdir_str,
                    dry_run,
                )
                .0
            } else {
                resolve_for_agent(
                    agent,
                    None,
                    mission_tier,
                    &[],
                    &self.default_enabled_mcp_names(),
                    PathBuf::from(&workdir_str),
                    &guardrails.default_mission_budget,
                    self.memory_config().proactive_wiki_recall,
                    dry_run,
                )
            };
            let is_mission_self_report = ctx.mission_id.is_some()
                && matches!(
                    tool_name,
                    "jarvis_mission_record_deliverable"
                        | "jarvis_mission_add_deliverable"
                        | "jarvis_mission_complete"
                );
            let (category, risk, _outside_workspace) = if is_mission_self_report {
                (ActionCategory::ControlPlaneRead, RiskLevel::Low, false)
            } else {
                classify_app_tool_with_workspace(tool_name, arguments, Path::new(&workdir_str))
            };
            let target_resource = match tool_name {
                "jarvis_browser_open" => arguments
                    .get("url")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                "jarvis_browser_screenshot" => arguments
                    .get("save_path")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                _ => None,
            };
            let eval_ctx = PolicyEvalContext {
                thread_id: ctx.thread_id.clone(),
                default_mission_budget: guardrails.default_mission_budget.clone(),
                budgets_enabled: guardrails.budgets_enabled,
            };
            let effective_args = if let Some(spec_id) =
                crate::policy::activate_specialist_lookup_id(tool_name, arguments)
            {
                let clean_id: String = spec_id
                    .trim()
                    .to_ascii_lowercase()
                    .chars()
                    .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_' || *c == '-')
                    .collect();
                match self.get_agent(&clean_id) {
                    Ok(def) => crate::policy::enrich_activate_specialist_args(
                        arguments,
                        &def.meta.id,
                        def.resolved_autonomy_tier(),
                    ),
                    Err(_) => arguments.clone(),
                }
            } else {
                arguments.clone()
            };
            let policy_req = PolicyRequest {
                source: PolicyCallSource::ControlPlaneAppTool,
                tool_name: tool_name.to_string(),
                arguments: effective_args,
                category,
                risk,
                target_resource,
                harness_reason: None,
            };

            match self.policy.evaluate(&spec, &eval_ctx, &policy_req).await {
                PolicyDecision::Allow { .. } => {}
                PolicyDecision::Deny { reason, code } => {
                    let _ = self.bus.publish(
                        BusEvent::new(
                            format!("policy.denied.{}", ctx.agent_id),
                            EventKind::PolicyDecisionRecorded,
                            Some(ctx.agent_id.clone()),
                            Some(ctx.thread_id.clone()),
                            Some(ctx.run_id.clone()),
                            ctx.correlation.clone(),
                            json!({
                                "tool_name": tool_name,
                                "outcome": "deny",
                                "code": code,
                                "reason": reason,
                            }),
                        )
                        .with_mission_id(ctx.mission_id.clone()),
                    );
                    let msg = format!(
                        "Denied by Jarvis policy ({code:?}): `{tool_name}` — {reason}"
                    );
                    return (false, msg, Some(reason));
                }
                PolicyDecision::RequireApproval {
                    reason,
                    risk,
                    category,
                    ..
                } => {
                    let approval_id = uuid::Uuid::new_v4().to_string();
                    let (tx, rx) = oneshot::channel::<AppToolApprovalDecision>();

                    // Register the wakeup handle BEFORE persisting to SQLite or publishing on the
                    // bus so an immediate concurrent `resolve_approval` can never miss the handle
                    // and fall through to the durable restart wakeup path.
                    if let Ok(mut g) = self.pending_harness_approvals.write() {
                        g.insert(
                            approval_id.clone(),
                            PendingHarnessApproval {
                                run_id: ctx.run_id.clone(),
                                thread_id: ctx.thread_id.clone(),
                                agent_id: ctx.agent_id.clone(),
                                wakeup: ApprovalWakeup::InProcessTool(tx),
                            },
                        );
                    }

                    let approval = match self.db.create_approval_full(
                        &approval_id,
                        &ctx.run_id,
                        &ctx.thread_id,
                        &ctx.agent_id,
                        tool_name,
                        arguments.clone(),
                        &reason,
                        Some(risk),
                        Some(category),
                    ) {
                        Ok(rec) => rec,
                        Err(err) => {
                            if let Ok(mut g) = self.pending_harness_approvals.write() {
                                g.remove(&approval_id);
                            }
                            error!(
                                approval_id = %approval_id,
                                tool = %tool_name,
                                %err,
                                "Failed to persist control-plane approval request; blocking tool execution"
                            );
                            let msg = format!(
                                "Failed to create approval gate for `{tool_name}`: {err}"
                            );
                            return (false, format!("Error: {msg}"), Some(msg));
                        }
                    };

                    if self
                        .pending_harness_approvals
                        .read()
                        .ok()
                        .is_some_and(|g| g.contains_key(&approval_id))
                    {
                        let _ = self.db.update_run(
                            &ctx.run_id,
                            RunStatus::WaitingApproval,
                            step_num,
                            None,
                        );
                        // Park compute permit and suspend mission wall-clock while waiting on human approval
                        self.park_run_permit(&ctx.run_id).await;
                        if !self
                            .pending_harness_approvals
                            .read()
                            .ok()
                            .is_some_and(|g| g.contains_key(&approval_id))
                        {
                            // Approval resolved concurrently while parking -> restore permit & Running status
                            self.resume_run_permit(&ctx.run_id).await;
                            let _ = self.db.update_run(
                                &ctx.run_id,
                                RunStatus::Running,
                                step_num,
                                None,
                            );
                        } else if let Some(ref mid) = ctx.mission_id {
                            self.budget_signals.emit(
                                mid,
                                BudgetSignal::RunPausedForHuman {
                                    run_id: ctx.run_id.clone(),
                                },
                            );
                        }
                    }
                    let _ = self.bus.publish(
                        BusEvent::new(
                            format!("approval.requested.{}", ctx.agent_id),
                            EventKind::ApprovalRequested,
                            Some(ctx.agent_id.clone()),
                            Some(ctx.thread_id.clone()),
                            Some(ctx.run_id.clone()),
                            ctx.correlation.clone(),
                            json!({
                                "approval": approval,
                                "kind": "control_plane",
                                "risk": risk,
                                "category": category,
                            }),
                        )
                        .with_mission_id(ctx.mission_id.clone()),
                    );

                    match rx.await {
                        Ok(decision) if decision.approved => {}
                        Ok(decision) => {
                            let note_suffix = decision
                                .note
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(|n| format!(" User note: {n}"))
                                .unwrap_or_default();
                            let msg = format!(
                                "Rejected by user: `{tool_name}` ({reason}) was not approved.{note_suffix} Do NOT retry or bypass this action via shell, PowerShell, or another tool; acknowledge the rejection clearly to the user."
                            );
                            return (false, msg, Some("Rejected by user".to_string()));
                        }
                        Err(_) => {
                            let msg = format!(
                                "Action `{tool_name}` was canceled before approval was granted."
                            );
                            return (false, msg, Some("Canceled".to_string()));
                        }
                    }
                }
            }
        }

        let exec_result = if let Some(executor) = self.tool_executor.get() {
            executor.execute(ctx, tool_name, arguments).await
        } else {
            Err(anyhow!(
                "No ToolExecutor registered on AgentRuntime; cannot execute app tool `{tool_name}`"
            ))
        };

        match exec_result {
            Ok(val) => {
                let text =
                    serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
                (true, text, None)
            }
            Err(err) => {
                let msg = format!("{err:#}");
                (false, format!("Error: {msg}"), Some(msg))
            }
        }
    }

    pub async fn resolve_clarification(
        self: &Arc<Self>,
        clarification_id: &str,
        answer: Option<String>,
        remember: bool,
        dismissed: bool,
    ) -> Result<(ClarificationRecord, Option<String>)> {
        let clean_answer = answer
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let updated = self
            .db
            .answer_clarification(
                clarification_id,
                clean_answer.clone(),
                remember && !dismissed && clean_answer.is_some(),
                dismissed,
            )?
            .ok_or_else(|| {
                anyhow!("clarification `{clarification_id}` not found or already answered")
            })?;

        let mission_id = updated
            .mission_id
            .clone()
            .or_else(|| {
                self.db
                    .get_run(&updated.run_id)
                    .ok()
                    .flatten()
                    .and_then(|r| r.mission_id)
            })
            .or_else(|| {
                self.db
                    .get_thread(&updated.thread_id)
                    .ok()
                    .flatten()
                    .and_then(|t| t.mission_id)
            });

        let mut memory_key: Option<String> = None;
        if remember && !dismissed {
            if let Some(ref ans) = clean_answer {
                let key = updated
                    .remember_key
                    .clone()
                    .filter(|k| !k.trim().is_empty())
                    .unwrap_or_else(|| format!("clarification:{}", derive_memory_slug(&updated.question)));
                let _ = self
                    .db
                    .upsert_memory_record(&updated.agent_id, &key, ans);
                let _ = self
                    .kb
                    .upsert_remembered_fact(&updated.agent_id, &key, ans);
                memory_key = Some(key);
            }
        }

        if !dismissed {
            if let Some(ref ans) = clean_answer {
                if self.continuity_config().enabled {
                    let continuity = Arc::clone(&self.continuity);
                    let default_zone = self.continuity_config().default_zone;
                    let thread_info = self.db.get_thread(&updated.thread_id).ok().flatten();
                    let workdir = thread_info
                        .as_ref()
                        .and_then(|t| t.working_directory.clone());
                    let thread_mission_id =
                        mission_id.clone().or_else(|| thread_info.and_then(|t| t.mission_id));
                    let meta = json!({
                        "clarification_id": updated.id,
                        "remember": remember,
                        "memory_key": memory_key,
                        "explicit_human_feedback": true,
                    });
                    let scope_str =
                        jarvis_core::infer_scope_from_context(workdir.as_deref(), &meta);
                    let zone = jarvis_core::infer_zone_from_context(
                        workdir.as_deref(),
                        Some(&scope_str),
                        &default_zone,
                    );
                    let signal = ContinuitySignal {
                        event_id: format!("clarification:{}", updated.id),
                        source_kind: "clarification_answer".to_string(),
                        agent_id: Some(updated.agent_id.clone()),
                        thread_id: Some(updated.thread_id.clone()),
                        run_id: Some(updated.run_id.clone()),
                        mission_id: thread_mission_id,
                        zone,
                        scope: scope_str,
                        title: Some(updated.question.clone()),
                        text: format!("Question: {}\nUser answer: {}", updated.question, ans),
                        metadata: meta,
                        occurred_at: Utc::now(),
                    };
                    tokio::spawn(async move {
                        if let Err(err) = continuity.ingest_signal(signal).await {
                            warn!(%err, "Failed to ingest clarification answer continuity signal");
                        }
                    });
                }
            }
        }

        let correlation = CorrelationContext {
            correlation_id: updated.correlation_id.clone(),
            hop_count: 0,
            causation_event_id: None,
        };
        let _ = self.bus.publish(
            BusEvent::new(
                format!("clarification.{}", updated.id),
                EventKind::ClarificationAnswered,
                Some(updated.agent_id.clone()),
                Some(updated.thread_id.clone()),
                Some(updated.run_id.clone()),
                correlation,
                json!({
                    "clarification_id": updated.id,
                    "answer": updated.answer,
                    "dismissed": dismissed,
                    "remembered": updated.remembered,
                    "memory_key": memory_key,
                }),
            )
            .with_mission_id(mission_id.clone()),
        );

        let harness_pending = self
            .pending_harness_clarifications
            .write()
            .ok()
            .and_then(|mut g| g.remove(clarification_id));

        if let Some(pending) = harness_pending {
            self.resume_run_permit(&pending.run_id).await;
            update_run_preserving_steps(&self.db, &pending.run_id, RunStatus::Running, None);
            if let Some(ref mid) = mission_id {
                self.budget_signals.emit(
                    mid,
                    BudgetSignal::RunResumedFromHuman {
                        run_id: pending.run_id.clone(),
                    },
                );
            }
            let answer_str = clean_answer.unwrap_or_default();
            let was_freeform = dismissed
                || !updated
                    .options
                    .iter()
                    .any(|opt| opt.eq_ignore_ascii_case(&answer_str));
            self.harness
                .respond_user_input(clarification_id, answer_str, was_freeform, dismissed)
                .await?;
        } else {
            if let Some(ref mid) = mission_id {
                self.budget_signals.emit(
                    mid,
                    BudgetSignal::RunResumedFromHuman {
                        run_id: updated.run_id.clone(),
                    },
                );
            }
            if !dismissed {
                // Durable restart-safe wakeup: resume sleeping thread cleanly if daemon restarted
                // while waiting for the human's clarification answer.
                if let Some(answer_str) = clean_answer {
                    if let Ok(Some(thread)) = self.db.get_thread(&updated.thread_id) {
                        if let Ok(agent) = self.get_agent(&updated.agent_id) {
                            let resume_prompt = format!(
                                "Answer to your clarification question \"{}\": {}",
                                updated.question, answer_str
                            );
                            update_run_preserving_steps(
                                &self.db,
                                &updated.run_id,
                                RunStatus::Completed,
                                None,
                            );
                            let _ = self.db.append_message(
                                &updated.thread_id,
                                "user",
                                &resume_prompt,
                                None,
                                None,
                            );
                            let _ = self.spawn_run(
                                agent,
                                thread,
                                resume_prompt,
                                Vec::new(),
                                false,
                                "clarification_resumed".to_string(),
                                CorrelationContext {
                                    correlation_id: updated.correlation_id.clone(),
                                    hop_count: 0,
                                    causation_event_id: None,
                                },
                            );
                        }
                    }
                }
            }
        }

        Ok((updated, memory_key))
    }

}