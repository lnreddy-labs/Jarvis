//! Layer 4B — Mission Engine & Safety Envelope (`01-mission-schema.md` & `02-workforce-modules.md`).
//!
//! Public `MissionService` signatures are strictly preserved for Wave 2B parallel consumers
//! (`jarvisd-api` and `jarvisd-tools-sched`).

pub mod budget;
pub mod idempotency;
pub mod lifecycle;
pub mod recovery;
pub mod swarm;

#[cfg(test)]
mod tests;

use crate::db::missions::{
    DeliverableListFilter, MissionListFilter, MissionRecoveryReport, NewMissionStepParams,
};
use crate::state::AgentRuntime;
use anyhow::{anyhow, Result};
use jarvis_core::{
    BusEvent, CancelMissionRequest, CaptureToWikiResponse, CompleteMissionRequest,
    CorrelationContext, CreateMissionDeliverableRequest, CreateMissionRequest,
    CreateMissionResponse, EventKind, FailMissionRequest, MissionDeliverable,
    MissionDetailResponse, MissionEventRecord, MissionRecord, MissionStepKind, MissionStepRecord,
    MissionStepStatus, PromoteThreadToMissionRequest, ResumeMissionRequest,
    SaveDeliverableToWikiRequest, UpdateMissionBudgetRequest, UpdateMissionDeliverableRequest,
    UpdateMissionRequest,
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

    #[allow(dead_code)]
    pub fn runtime(&self) -> &Arc<AgentRuntime> {
        &self.rt
    }

    /// Create a new `single` or `swarm` Mission with SHA-256 idempotency deduplication,
    /// Stage 1 pre-flight budget check, and Stage 2 live `MissionBudgetWatchdog`.
    pub async fn create_mission(
        &self,
        req: CreateMissionRequest,
        idempotency_header: Option<&str>,
    ) -> Result<CreateMissionResponse> {
        lifecycle::create_mission(&self.rt, req, idempotency_header).await
    }

    /// Promote an existing chat thread into a tracked `single` or `swarm` Mission.
    pub async fn promote_thread(
        &self,
        thread_id: &str,
        req: PromoteThreadToMissionRequest,
    ) -> Result<CreateMissionResponse> {
        lifecycle::promote_thread(&self.rt, thread_id, req).await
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
        let swarm_detail = match mission.swarm_id.as_deref() {
            Some(sid) => swarm::get_swarm_detail(&self.rt, sid)?,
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
            swarm: swarm_detail,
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
            lifecycle::emit_mission_updated(&self.rt, m, None, "Mission updated");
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
            lifecycle::emit_mission_updated(&self.rt, m, None, "Mission budget updated");
        }
        Ok(updated)
    }

    pub async fn resume_mission(
        &self,
        mission_id: &str,
        req: ResumeMissionRequest,
    ) -> Result<MissionRecord> {
        lifecycle::resume_mission(&self.rt, mission_id, req).await
    }

    pub async fn cancel_mission(
        &self,
        mission_id: &str,
        req: CancelMissionRequest,
    ) -> Result<MissionRecord> {
        lifecycle::cancel_mission(&self.rt, mission_id, req).await
    }

    pub async fn fail_mission(
        &self,
        mission_id: &str,
        req: FailMissionRequest,
    ) -> Result<MissionRecord> {
        lifecycle::fail_mission(&self.rt, mission_id, req).await
    }

    pub async fn complete_mission(
        &self,
        mission_id: &str,
        req: CompleteMissionRequest,
    ) -> Result<MissionRecord> {
        lifecycle::complete_mission(&self.rt, mission_id, req).await
    }

    pub async fn delete_mission(&self, mission_id: &str, force: bool) -> Result<bool> {
        lifecycle::delete_mission(&self.rt, mission_id, force).await
    }

    pub fn list_mission_events(
        &self,
        mission_id: &str,
        since_seq: Option<i64>,
        limit: usize,
    ) -> Result<Vec<MissionEventRecord>> {
        self.rt.db.list_mission_events(mission_id, since_seq, limit)
    }

    #[allow(dead_code)]
    pub fn add_mission_step(
        &self,
        mission_id: &str,
        step_kind: MissionStepKind,
        title: String,
        agent_id: String,
        archetype: Option<jarvis_core::ArchetypeId>,
        roster_name: Option<String>,
    ) -> Result<MissionStepRecord> {
        let next_idx = self
            .rt
            .db
            .list_mission_steps(mission_id)
            .map(|list| list.iter().map(|s| s.step_index).max().unwrap_or(0) + 1)
            .unwrap_or(1);
        let step = self.rt.db.create_mission_step(NewMissionStepParams {
            mission_id: mission_id.to_string(),
            step_index: next_idx,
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
        let corr = self
            .rt
            .db
            .get_mission(mission_id)
            .ok()
            .flatten()
            .map(|m| m.correlation_id)
            .unwrap_or_else(|| CorrelationContext::root().correlation_id);
        lifecycle::emit_mission_step_updated(&self.rt, mission_id, &step, &corr);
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
            deliverable.agent_id.as_deref().unwrap_or("system"),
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
        recovery::recover_interrupted_on_boot(&self.rt)
    }
}
