//! Layer 4B — Mission Service Facade (`01-mission-schema.md` & `02-workforce-modules.md`).
//!
//! Wave 2A establishes the complete public `MissionService` API backed by SQLite (`db::missions`)
//! and Layer 3C (`state.rs`) so Wave 2B's `jarvisd-missions` (Stage 1/2 watchdog, full swarm
//! orchestration, idempotency conflict hashing), `jarvisd-tools-sched`, and `jarvisd-api` can
//! all build concurrently against one stable facade with zero file collisions.

use crate::db::missions::{
    DeliverableListFilter, MissionListFilter, MissionRecoveryReport, NewMissionParams,
    NewMissionStepParams,
};
use crate::db::CreateThreadOptions;
use crate::state::{AgentRuntime, CancelReason};
use anyhow::{anyhow, Result};
use jarvis_core::{
    BusEvent, CancelMissionRequest, CaptureToWikiResponse, CompleteMissionRequest,
    CorrelationContext, CreateMissionDeliverableRequest, CreateMissionRequest,
    CreateMissionResponse, EventKind, FailMissionRequest, MissionBudget, MissionDeliverable,
    MissionDetailResponse, MissionEventRecord, MissionMode, MissionRecord, MissionSource,
    MissionStatus, MissionStepKind, MissionStepRecord, MissionStepStatus,
    PromoteThreadToMissionRequest, ResumeMissionRequest, SaveDeliverableToWikiRequest,
    UpdateMissionBudgetRequest, UpdateMissionDeliverableRequest, UpdateMissionRequest,
    UpdateTaskRequest,
};
use serde_json::json;
use std::fs;
use std::sync::Arc;

#[derive(Clone)]
pub struct MissionService {
    rt: Arc<AgentRuntime>,
}

impl MissionService {
    pub fn new(rt: Arc<AgentRuntime>) -> Self {
        Self { rt }
    }

    pub fn runtime(&self) -> &Arc<AgentRuntime> {
        &self.rt
    }

    /// Create a new `single` or `swarm` Mission with optional idempotency deduplication.
    pub async fn create_mission(
        &self,
        req: CreateMissionRequest,
        idempotency_header: Option<&str>,
    ) -> Result<CreateMissionResponse> {
        let goal = req.goal.trim();
        if goal.is_empty() {
            return Err(anyhow!("mission `goal` cannot be empty"));
        }

        let effective_key = idempotency_header
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                req.idempotency_key
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(str::to_string);

        if let Some(ref key) = effective_key {
            if let Some(existing) = self.rt.db.find_mission_by_idempotency_key(key)? {
                return Ok(CreateMissionResponse {
                    mission: existing,
                    deduplicated: true,
                });
            }
        }

        let owner_agent_id = req
            .owner_agent_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("jarvis")
            .to_string();

        let owner_agent = self.rt.get_agent(&owner_agent_id).ok();
        let guardrails = self.rt.guardrails_config();
        let resolved_budget: MissionBudget = req.budget.clone().unwrap_or_else(|| {
            owner_agent
                .as_ref()
                .and_then(|a| a.meta.default_budget.as_ref())
                .map(|d| d.to_mission_budget(&guardrails.default_mission_budget))
                .unwrap_or_else(|| guardrails.default_mission_budget.clone())
        });

        let autonomy_tier = req.autonomy_tier.unwrap_or_else(|| {
            owner_agent
                .as_ref()
                .map(|a| a.resolved_autonomy_tier())
                .unwrap_or_default()
        });

        let title = req
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| crate::db::derive_thread_title_from_prompt(goal));

        let working_directory = req
            .working_directory
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| Some(self.rt.current_default_working_directory()));

        // Reuse or create coordinator thread
        let coordinator_thread_id = match req
            .coordinator_thread_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(tid) => Some(tid.to_string()),
            None => {
                let default_mcps = self.rt.default_chat_mcp_names();
                let created = self.rt.db.create_thread_with_options(
                    &owner_agent_id,
                    &title,
                    CreateThreadOptions {
                        harness: None,
                        working_directory: working_directory.clone(),
                        permission_mode: None,
                        agent_mode: Some("autopilot".to_string()),
                        enabled_mcp_servers: None,
                        model: req.model.clone(),
                    },
                    working_directory.as_deref(),
                    &default_mcps,
                )?;
                Some(created.id)
            }
        };

        let correlation = CorrelationContext::root();
        let initial_status = if req.auto_start {
            MissionStatus::Running
        } else {
            MissionStatus::Queued
        };

        let mission = self.rt.db.create_mission(NewMissionParams {
            title,
            goal: goal.to_string(),
            mode: req.mode,
            status: initial_status,
            source: req.source.unwrap_or(MissionSource::Chat),
            source_ref: req.source_ref,
            idempotency_key: effective_key.clone(),
            owner_agent_id: owner_agent_id.clone(),
            coordinator_thread_id: coordinator_thread_id.clone(),
            swarm_id: None,
            working_directory,
            model: req.model,
            autonomy_tier,
            priority: req.priority.unwrap_or_else(|| "normal".to_string()),
            budget: resolved_budget,
            correlation_id: correlation.correlation_id.clone(),
            metadata: req.metadata,
        })?;

        if let Some(ref key) = effective_key {
            let _ = self.rt.db.upsert_idempotency_record(
                key,
                "mission_create",
                "mission",
                &mission.id,
                None,
                None,
                guardrails.idempotency_ttl_secs,
            );
        }

        for task_id in &req.task_ids {
            let _ = self.rt.db.update_task(
                task_id,
                &UpdateTaskRequest {
                    mission_id: Some(mission.id.clone()),
                    ..Default::default()
                },
            );
        }

        let _ = self.rt.db.append_mission_event(
            &mission.id,
            "created",
            "user",
            None,
            Some(mission.status),
            None,
            None,
            &format!("Mission `{}` created ({})", mission.title, mission.mode.as_str()),
            json!({ "mode": mission.mode, "owner_agent_id": owner_agent_id }),
        );

        let _ = self.rt.bus.publish(
            BusEvent::new(
                format!("mission.{}.created", mission.id),
                EventKind::MissionCreated,
                Some(mission.owner_agent_id.clone()),
                mission.coordinator_thread_id.clone(),
                None,
                correlation,
                json!({ "mission": mission }),
            )
            .with_mission_id(Some(mission.id.clone())),
        );

        Ok(CreateMissionResponse {
            mission,
            deduplicated: false,
        })
    }

    /// Promote an existing chat thread into a tracked `single` or `swarm` Mission.
    pub async fn promote_thread(
        &self,
        thread_id: &str,
        req: PromoteThreadToMissionRequest,
    ) -> Result<CreateMissionResponse> {
        let thread = self
            .rt
            .db
            .get_thread(thread_id)?
            .ok_or_else(|| anyhow!("thread `{thread_id}` not found"))?;

        let goal = req
            .goal
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                self.rt
                    .db
                    .get_latest_user_prompt_for_thread(thread_id)
                    .ok()
                    .flatten()
            })
            .unwrap_or_else(|| thread.title.clone());

        self.create_mission(
            CreateMissionRequest {
                title: req.title.or_else(|| Some(thread.title.clone())),
                goal,
                mode: req.mode,
                source: Some(MissionSource::Chat),
                source_ref: Some(format!("thread:{thread_id}")),
                idempotency_key: None,
                owner_agent_id: req.owner_agent_id.or(Some(thread.agent_id)),
                coordinator_thread_id: Some(thread.id),
                working_directory: thread.working_directory,
                model: thread.model,
                autonomy_tier: None,
                priority: None,
                budget: req.budget,
                workers: req.workers,
                task_ids: Vec::new(),
                auto_start: req.auto_start,
                metadata: json!({ "promoted_from_thread": thread_id }),
            },
            None,
        )
        .await
    }

    pub fn get_mission(&self, mission_id: &str) -> Result<Option<MissionRecord>> {
        self.rt.db.get_mission(mission_id)
    }

    pub fn get_mission_detail(&self, mission_id: &str) -> Result<Option<MissionDetailResponse>> {
        let Some(mission) = self.rt.db.get_mission(mission_id)? else {
            return Ok(None);
        };
        let steps = self.rt.db.list_mission_steps(mission_id)?;
        let runs = self.rt.db.list_runs_for_mission(mission_id)?;
        let deliverables = self.rt.db.list_mission_deliverables(&DeliverableListFilter {
            mission_id: Some(mission_id.to_string()),
            ..Default::default()
        })?;
        let events = self.rt.db.list_mission_events(mission_id, None, 200)?;
        let swarm = match mission.swarm_id.as_deref() {
            Some(sid) => crate::swarm::get_swarm_detail(&self.rt, sid)?,
            None => None,
        };
        let pending_approvals = self.rt.db.list_approvals_for_mission(mission_id, true)?;
        let pending_clarifications = self
            .rt
            .db
            .list_clarifications_for_mission(mission_id, true)?;
        let linked_tasks = self.rt.db.list_tasks_for_mission(mission_id)?;

        Ok(Some(MissionDetailResponse {
            mission,
            steps,
            runs,
            deliverables,
            events,
            swarm,
            pending_approvals,
            pending_clarifications,
            linked_tasks,
        }))
    }

    pub fn list_missions(&self, filter: &MissionListFilter) -> Result<Vec<MissionRecord>> {
        self.rt.db.list_missions(filter)
    }

    pub async fn update_mission(
        &self,
        mission_id: &str,
        req: UpdateMissionRequest,
    ) -> Result<Option<MissionRecord>> {
        let updated = self.rt.db.update_mission_fields(
            mission_id,
            req.title.as_deref(),
            req.priority.as_deref(),
            req.working_directory.as_deref(),
            req.model.as_deref(),
            req.autonomy_tier,
            req.budget.as_ref(),
            None,
            None,
            None,
        )?;
        if let Some(ref m) = updated {
            self.emit_mission_updated(m, None, "Mission updated");
        }
        Ok(updated)
    }

    pub async fn update_budget(
        &self,
        mission_id: &str,
        req: UpdateMissionBudgetRequest,
    ) -> Result<Option<MissionRecord>> {
        let Some(current) = self.rt.db.get_mission(mission_id)? else {
            return Ok(None);
        };
        let next_budget = req.apply_to(&current.budget);
        let updated = self.rt.db.update_mission_fields(
            mission_id,
            None,
            None,
            None,
            None,
            None,
            Some(&next_budget),
            None,
            None,
            None,
        )?;
        if let Some(ref m) = updated {
            self.emit_mission_updated(m, None, "Mission budget updated");
        }
        Ok(updated)
    }

    pub async fn resume_mission(
        &self,
        mission_id: &str,
        req: ResumeMissionRequest,
    ) -> Result<MissionRecord> {
        let current = self
            .rt
            .db
            .get_mission(mission_id)?
            .ok_or_else(|| anyhow!("mission `{mission_id}` not found"))?;

        if !current.status.is_resumable() {
            return Err(anyhow!(
                "mission `{mission_id}` in status `{}` cannot be resumed",
                current.status.as_str()
            ));
        }

        if current.status == MissionStatus::PausedBudget {
            let Some(ref override_budget) = req.budget_override else {
                return Err(anyhow!(
                    "resuming a `paused_budget` mission requires `budget_override` raising the breached dimension"
                ));
            };
            if let Some(ref breach) = current.budget_breach {
                if !override_budget.satisfies_breach_override(breach) {
                    return Err(anyhow!(
                        "provided `budget_override` does not strictly raise breached dimension `{:?}`",
                        breach.dimension
                    ));
                }
            }
            let _ = self.rt.db.update_mission_fields(
                mission_id,
                None,
                None,
                None,
                None,
                None,
                Some(override_budget),
                None,
                None,
                None,
            )?;
            let _ = self.rt.db.append_mission_event(
                mission_id,
                "budget_override",
                "user",
                Some(current.status),
                None,
                None,
                None,
                "Mission budget raised for resume",
                json!({ "budget": override_budget }),
            );
        } else if let Some(ref override_budget) = req.budget_override {
            let _ = self.rt.db.update_mission_fields(
                mission_id,
                None,
                None,
                None,
                None,
                None,
                Some(override_budget),
                None,
                None,
                None,
            )?;
        }

        let (prev, updated) = self.rt.db.transition_mission_status(
            mission_id,
            MissionStatus::Running,
            Some(None),
            Some(None),
            None,
            None,
        )?;
        let _ = self.rt.db.append_mission_event(
            mission_id,
            "resumed",
            "user",
            Some(prev),
            Some(MissionStatus::Running),
            None,
            None,
            req.instruction.as_deref().unwrap_or("Mission resumed"),
            json!({ "retry_interrupted_steps": req.retry_interrupted_steps }),
        );
        self.emit_mission_updated(&updated, Some(prev), "Mission resumed");
        Ok(updated)
    }

    pub async fn cancel_mission(
        &self,
        mission_id: &str,
        req: CancelMissionRequest,
    ) -> Result<MissionRecord> {
        let note = req
            .reason
            .unwrap_or_else(|| "Canceled by user.".to_string());
        let canceled_runs = self
            .rt
            .cancel_mission_runs(mission_id, CancelReason::UserCanceled(note.clone()));
        for (_, sid) in canceled_runs {
            if let Some(session_id) = sid {
                let _ = self.rt.harness.cancel_session(&session_id, None).await;
            }
        }
        let (prev, updated) = self.rt.db.transition_mission_status(
            mission_id,
            MissionStatus::Canceled,
            Some(Some(&note)),
            None,
            None,
            Some(&note),
        )?;
        if let Some(ref sid) = updated.swarm_id {
            let _ = self.rt.db.update_swarm_status(sid, "paused");
        }
        let _ = self.rt.db.append_mission_event(
            mission_id,
            "canceled",
            "user",
            Some(prev),
            Some(MissionStatus::Canceled),
            None,
            None,
            &note,
            json!({}),
        );
        self.emit_mission_updated(&updated, Some(prev), &note);
        Ok(updated)
    }

    pub async fn fail_mission(
        &self,
        mission_id: &str,
        req: FailMissionRequest,
    ) -> Result<MissionRecord> {
        let reason = req
            .reason
            .unwrap_or_else(|| "Marked failed by user.".to_string());
        let (prev, updated) = self.rt.db.transition_mission_status(
            mission_id,
            MissionStatus::Failed,
            Some(Some(&reason)),
            None,
            None,
            Some(&reason),
        )?;
        if let Some(ref sid) = updated.swarm_id {
            let _ = self.rt.db.update_swarm_status(sid, "failed");
        }
        let _ = self.rt.db.append_mission_event(
            mission_id,
            "status_changed",
            "user",
            Some(prev),
            Some(MissionStatus::Failed),
            None,
            None,
            &reason,
            json!({}),
        );
        self.emit_mission_updated(&updated, Some(prev), &reason);
        Ok(updated)
    }

    pub async fn complete_mission(
        &self,
        mission_id: &str,
        req: CompleteMissionRequest,
    ) -> Result<MissionRecord> {
        let current = self
            .rt
            .db
            .get_mission(mission_id)?
            .ok_or_else(|| anyhow!("mission `{mission_id}` not found"))?;
        if matches!(
            current.status,
            MissionStatus::PausedBudget | MissionStatus::Interrupted
        ) && !req.accept_partial
        {
            return Err(anyhow!(
                "completing a `{}` mission requires `accept_partial: true`",
                current.status.as_str()
            ));
        }
        let summary = req.summary.as_deref().unwrap_or("Mission completed.");
        let (prev, updated) = self.rt.db.transition_mission_status(
            mission_id,
            MissionStatus::Completed,
            Some(None),
            None,
            Some(summary),
            None,
        )?;
        if let Some(ref sid) = updated.swarm_id {
            let _ = self.rt.db.update_swarm_status(sid, "completed");
        }
        let _ = self.rt.db.append_mission_event(
            mission_id,
            "status_changed",
            "user",
            Some(prev),
            Some(MissionStatus::Completed),
            None,
            None,
            summary,
            json!({ "accept_partial": req.accept_partial }),
        );
        self.emit_mission_updated(&updated, Some(prev), summary);
        Ok(updated)
    }

    pub async fn delete_mission(&self, mission_id: &str, force: bool) -> Result<bool> {
        let Some(existing) = self.rt.db.get_mission(mission_id)? else {
            return Ok(false);
        };
        if existing.status.is_active() {
            if !force {
                return Err(anyhow!(
                    "cannot delete active mission `{mission_id}` without `force=true`"
                ));
            }
            let _ = self
                .cancel_mission(
                    mission_id,
                    CancelMissionRequest {
                        reason: Some("Canceled prior to deletion.".to_string()),
                    },
                )
                .await;
        }
        self.rt.db.delete_mission(mission_id)
    }

    pub fn list_mission_events(
        &self,
        mission_id: &str,
        since_seq: Option<i64>,
        limit: usize,
    ) -> Result<Vec<MissionEventRecord>> {
        self.rt.db.list_mission_events(mission_id, since_seq, limit)
    }

    pub fn add_mission_step(
        &self,
        mission_id: &str,
        step_kind: MissionStepKind,
        title: String,
        agent_id: String,
        archetype: Option<jarvis_core::ArchetypeId>,
        roster_name: Option<String>,
    ) -> Result<MissionStepRecord> {
        let step = self.rt.db.create_mission_step(NewMissionStepParams {
            mission_id: mission_id.to_string(),
            step_index: 0,
            step_kind,
            title,
            agent_id,
            archetype,
            roster_name,
            status: MissionStepStatus::Pending,
            thread_id: None,
            run_id: None,
            swarm_worker_id: None,
            model: None,
        })?;
        let _ = self.rt.bus.publish(
            BusEvent::new(
                format!("mission.{mission_id}.step"),
                EventKind::MissionStepUpdated,
                Some(step.agent_id.clone()),
                step.thread_id.clone(),
                step.run_id.clone(),
                CorrelationContext::root(),
                json!({ "mission_id": mission_id, "step": step }),
            )
            .with_mission_id(Some(mission_id.to_string())),
        );
        Ok(step)
    }

    pub fn record_deliverable(
        &self,
        mission_id: &str,
        req: CreateMissionDeliverableRequest,
    ) -> Result<MissionDeliverable> {
        let deliverable = self.rt.db.create_mission_deliverable(mission_id, &req)?;
        let _ = self.rt.db.append_mission_event(
            mission_id,
            "deliverable_added",
            deliverable
                .agent_id
                .as_deref()
                .unwrap_or("system"),
            None,
            None,
            deliverable.run_id.as_deref(),
            deliverable.step_id.as_deref(),
            &format!("Deliverable added: {}", deliverable.title),
            json!({ "deliverable_id": deliverable.id, "kind": deliverable.kind }),
        );
        let _ = self.rt.bus.publish(
            BusEvent::new(
                format!("mission.{mission_id}.deliverable"),
                EventKind::MissionDeliverableCreated,
                deliverable.agent_id.clone(),
                deliverable.thread_id.clone(),
                deliverable.run_id.clone(),
                CorrelationContext::root(),
                json!({ "mission_id": mission_id, "deliverable": deliverable }),
            )
            .with_mission_id(Some(mission_id.to_string())),
        );
        Ok(deliverable)
    }

    pub fn update_deliverable(
        &self,
        mission_id: &str,
        deliverable_id: &str,
        req: UpdateMissionDeliverableRequest,
    ) -> Result<Option<MissionDeliverable>> {
        let updated = self.rt.db.update_mission_deliverable(deliverable_id, &req)?;
        if let Some(ref d) = updated {
            let _ = self.rt.bus.publish(
                BusEvent::new(
                    format!("mission.{mission_id}.deliverable"),
                    EventKind::MissionDeliverableUpdated,
                    d.agent_id.clone(),
                    d.thread_id.clone(),
                    d.run_id.clone(),
                    CorrelationContext::root(),
                    json!({ "mission_id": mission_id, "deliverable": d }),
                )
                .with_mission_id(Some(mission_id.to_string())),
            );
        }
        Ok(updated)
    }

    pub fn delete_deliverable(&self, deliverable_id: &str) -> Result<bool> {
        self.rt.db.delete_mission_deliverable(deliverable_id)
    }

    pub fn list_deliverables(
        &self,
        filter: &DeliverableListFilter,
    ) -> Result<Vec<MissionDeliverable>> {
        self.rt.db.list_mission_deliverables(filter)
    }

    /// Save an inline (`content`) or file-backed (`file_path`) deliverable into the Personal Knowledge Base.
    pub async fn save_deliverable_to_wiki(
        &self,
        deliverable_id: &str,
        req: SaveDeliverableToWikiRequest,
    ) -> Result<CaptureToWikiResponse> {
        let del = self
            .rt
            .db
            .get_mission_deliverable(deliverable_id)?
            .ok_or_else(|| anyhow!("deliverable `{deliverable_id}` not found"))?;

        let body = if let Some(ref content) = del.content {
            content.clone()
        } else if let Some(ref file_path) = del.file_path {
            fs::read_to_string(file_path).map_err(|err| {
                anyhow!("failed to read deliverable file `{file_path}`: {err}")
            })?
        } else {
            del.summary
                .clone()
                .or(del.uri.clone())
                .unwrap_or_else(|| del.title.clone())
        };

        let source_label = format!("mission:{}", del.mission_id);
        let saved = self
            .rt
            .kb
            .ingest_raw_source(&del.title, Some(&source_label), &body)?;

        Ok(CaptureToWikiResponse {
            saved_path: saved.path,
            compiled: req.compile,
            compile_thread_id: None,
            compile_run_id: None,
        })
    }

    /// Deterministic daemon startup recovery sweep (`01-mission-schema.md` §4.4).
    pub fn recover_interrupted_on_boot(&self) -> Result<MissionRecoveryReport> {
        let report = self.rt.db.recover_interrupted_execution_state()?;
        for mission in &report.recovered_missions {
            let _ = self.rt.bus.publish(
                BusEvent::new(
                    format!("mission.{}.recovered", mission.id),
                    EventKind::MissionRecovered,
                    Some(mission.owner_agent_id.clone()),
                    mission.coordinator_thread_id.clone(),
                    None,
                    CorrelationContext {
                        correlation_id: mission.correlation_id.clone(),
                        hop_count: 0,
                        causation_event_id: None,
                    },
                    json!({
                        "mission_id": mission.id,
                        "previous_status": "running",
                        "recovered_runs": report.recovered_runs,
                        "mission": mission,
                    }),
                )
                .with_mission_id(Some(mission.id.clone())),
            );
        }
        Ok(report)
    }

    fn emit_mission_updated(
        &self,
        mission: &MissionRecord,
        from_status: Option<MissionStatus>,
        reason: &str,
    ) {
        let _ = self.rt.bus.publish(
            BusEvent::new(
                format!("mission.{}.updated", mission.id),
                EventKind::MissionUpdated,
                Some(mission.owner_agent_id.clone()),
                mission.coordinator_thread_id.clone(),
                None,
                CorrelationContext {
                    correlation_id: mission.correlation_id.clone(),
                    hop_count: 0,
                    causation_event_id: None,
                },
                json!({
                    "mission": mission,
                    "from_status": from_status,
                    "to_status": mission.status,
                    "reason": reason,
                }),
            )
            .with_mission_id(Some(mission.id.clone())),
        );
    }
}
