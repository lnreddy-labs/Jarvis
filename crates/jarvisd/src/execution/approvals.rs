use crate::execution::derive_memory_slug;
use crate::policy::{classify_app_tool, PolicyCallSource, PolicyEvalContext, PolicyRequest};
use crate::state::{
    AgentRuntime, AppToolApprovalDecision, AppToolCallContext, ApprovalWakeup,
    PendingHarnessApproval,
};
use crate::workforce::resolve_for_agent;
use anyhow::{anyhow, Result};
use jarvis_core::{
    ApprovalDecisionRequest, ApprovalRecord, BusEvent, ClarificationRecord, CorrelationContext,
    EventKind, PolicyDecision, RunStatus,
};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::oneshot;
use tracing::error;

impl AgentRuntime {
    pub async fn resolve_approval(
        self: &Arc<Self>,
        approval_id: &str,
        approved: bool,
        scope: &str,
        note: Option<String>,
    ) -> Result<ApprovalRecord> {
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
            .with_mission_id(mission_id),
        );

        let req = ApprovalDecisionRequest {
            approved,
            note: note.clone(),
            scope: Some(scope.to_string()),
            grant_rule: None,
        };
        let _ = self.policy.record_approval_grant(&decided, &req).await;

        // If this approval belongs to a live Copilot SDK harness turn, resume it directly via RPC.
        let harness_pending = self
            .pending_harness_approvals
            .write()
            .ok()
            .and_then(|mut g| g.remove(approval_id));

        if let Some(pending) = harness_pending {
            let _ = self
                .db
                .update_run(&pending.run_id, RunStatus::Running, 0, None);
            match pending.wakeup {
                ApprovalWakeup::HarnessRpc => {
                    self.harness
                        .respond_permission(approval_id, approved, scope, note)
                        .await?;
                }
                ApprovalWakeup::InProcessTool(tx) => {
                    let _ = tx.send(AppToolApprovalDecision { approved, note });
                }
            }
            return Ok(decided);
        }

        // Durable restart-safe wakeup: if this approval's live RPC handle was lost across a
        // daemon restart, resume the persisted harness session by injecting the human's decision
        // as a follow-up turn.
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
                    decided.id, decided.tool_name, scope, note_suffix
                )
            } else {
                format!(
                    "Durable approval wakeup (approval `{}`): The user REJECTED the previously paused action `{}`.{} Do NOT execute that action; acknowledge the rejection and summarize any next steps.",
                    decided.id, decided.tool_name, note_suffix
                )
            };
            let _ = self
                .db
                .update_run(&decided.run_id, RunStatus::Completed, 0, None);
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

    /// Resolve an approval using the full `ApprovalDecisionRequest` (persists standing rules when
    /// `grant_rule.ttl_hours` or `scope == "standing"` is set).
    pub async fn resolve_approval_decision(
        self: &Arc<Self>,
        approval_id: &str,
        req: &ApprovalDecisionRequest,
    ) -> Result<ApprovalRecord> {
        let scope = req.resolved_scope();
        let decided = self
            .resolve_approval(approval_id, req.approved, scope, req.note.clone())
            .await?;
        let _ = self.policy.record_approval_grant(&decided, req).await;
        Ok(decided)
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
        let agent_def = self.get_agent(&ctx.agent_id).ok();
        let thread = self.db.get_thread(&ctx.thread_id).ok().flatten();
        let run = self.db.get_run(&ctx.run_id).ok().flatten();
        let dry_run = run.as_ref().map(|r| r.dry_run).unwrap_or(false);
        let guardrails = self.guardrails_config();
        let mission_tier = ctx
            .mission_id
            .as_deref()
            .and_then(|mid| self.db.get_mission(mid).ok().flatten())
            .map(|m| m.autonomy_tier);

        if let Some(ref agent) = agent_def {
            let workdir = thread
                .as_ref()
                .and_then(|t| t.working_directory.as_deref())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(self.current_default_working_directory()));
            let thread_mcps = thread
                .as_ref()
                .map(|t| t.enabled_mcp_servers.as_slice())
                .unwrap_or(&[]);
            let spec = resolve_for_agent(
                agent,
                thread.as_ref().map(|t| t.permission_mode.as_str()),
                mission_tier,
                thread_mcps,
                &self.default_enabled_mcp_names(),
                workdir,
                &guardrails.default_mission_budget,
                self.memory_config().proactive_wiki_recall,
                dry_run,
            );
            let (category, risk) = classify_app_tool(tool_name, arguments);
            let eval_ctx = PolicyEvalContext {
                thread_id: ctx.thread_id.clone(),
                run_id: ctx.run_id.clone(),
                mission_id: ctx.mission_id.clone(),
                default_mission_budget: guardrails.default_mission_budget.clone(),
                budgets_enabled: guardrails.budgets_enabled,
            };
            let policy_req = PolicyRequest {
                source: PolicyCallSource::ControlPlaneAppTool,
                tool_name: tool_name.to_string(),
                arguments: arguments.clone(),
                category,
                risk,
                target_resource: None,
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

                    let _ = self.db.update_run(
                        &ctx.run_id,
                        RunStatus::WaitingApproval,
                        step_num,
                        None,
                    );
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
            let legacy_ctx = crate::app_tools::AppToolContext {
                agent_id: ctx.agent_id.clone(),
                thread_id: ctx.thread_id.clone(),
                run_id: ctx.run_id.clone(),
                correlation: ctx.correlation.clone(),
            };
            crate::app_tools::execute_app_tool(self, &legacy_ctx, tool_name, arguments).await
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

        let correlation = CorrelationContext {
            correlation_id: updated.correlation_id.clone(),
            hop_count: 0,
            causation_event_id: None,
        };
        let _ = self.bus.publish(BusEvent::new(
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
        ));

        let harness_pending = self
            .pending_harness_clarifications
            .write()
            .ok()
            .and_then(|mut g| g.remove(clarification_id));

        if let Some(pending) = harness_pending {
            let _ = self
                .db
                .update_run(&pending.run_id, RunStatus::Running, 0, None);
            let answer_str = clean_answer.unwrap_or_default();
            let was_freeform = dismissed
                || !updated
                    .options
                    .iter()
                    .any(|opt| opt.eq_ignore_ascii_case(&answer_str));
            self.harness
                .respond_user_input(clarification_id, answer_str, was_freeform, dismissed)
                .await?;
        } else if !dismissed {
            // Durable restart-safe wakeup: resume sleeping thread cleanly if daemon restarted
            // while waiting for the human's clarification answer.
            if let Some(answer_str) = clean_answer {
                if let Ok(Some(thread)) = self.db.get_thread(&updated.thread_id) {
                    if let Ok(agent) = self.get_agent(&updated.agent_id) {
                        let resume_prompt = format!(
                            "Answer to your clarification question \"{}\": {}",
                            updated.question, answer_str
                        );
                        let _ = self
                            .db
                            .update_run(&updated.run_id, RunStatus::Completed, 0, None);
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

        Ok((updated, memory_key))
    }

}