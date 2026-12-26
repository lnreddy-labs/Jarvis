//! Phase 2 Deterministic Daemon Restart Recovery (`01-mission-schema.md` §4.4).

use crate::db::missions::MissionRecoveryReport;
use crate::missions::idempotency;
use crate::state::AgentRuntime;
use anyhow::Result;
use jarvis_core::{BusEvent, CorrelationContext, EventKind};
use serde_json::json;
use tracing::{info, warn};

/// Phase 1 of deterministic daemon startup recovery:
/// 1. Atomically sweeps orphaned `running`, `waiting_approval`, `waiting_input`, `waiting_auth`
///    runs & subagent runs -> `interrupted`.
/// 2. Expires zombie `pending` approvals and dismisses zombie `pending` clarifications whose
///    in-memory sidecar RPC handles died on daemon exit.
/// 3. Sweeps orphaned `running` / `waiting_approval` / `waiting_input` missions -> `interrupted`
///    (checkpointing active elapsed time, pausing linked active swarms & stopping working workers,
///    and recording `mission_events(kind='recovered_interrupted')`).
/// 4. Prunes expired `idempotency_records`.
///
/// Callers in `main.rs` should run this before starting the scheduler or notification router,
/// then invoke [`emit_recovery_events`] after `NotificationRouter::spawn` attaches its subscriber.
pub fn sweep_interrupted_state_on_boot(rt: &AgentRuntime) -> Result<MissionRecoveryReport> {
    let report = rt.db.recover_interrupted_execution_state()?;

    match idempotency::prune_expired_idempotency(&rt.db) {
        Ok(pruned) if pruned > 0 => {
            info!(pruned, "Pruned expired idempotency_records on startup");
        }
        Err(err) => {
            warn!(%err, "Failed to prune expired idempotency_records on startup");
        }
        _ => {}
    }

    Ok(report)
}

/// Phase 2 of deterministic daemon startup recovery: emits durable `EventKind::MissionRecovered`
/// for every mission swept by [`sweep_interrupted_state_on_boot`].
pub fn emit_recovery_events(rt: &AgentRuntime, report: &MissionRecoveryReport) {
    for mission in &report.recovered_missions {
        let prev_status = mission
            .pause_reason
            .as_deref()
            .and_then(|r| r.rsplit_once(' ').map(|(_, s)| s.to_string()))
            .unwrap_or_else(|| "running".to_string());

        let _ = rt.bus.publish(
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
                    "previous_status": prev_status,
                    "recovered_runs": report.recovered_runs,
                    "expired_approvals": report.expired_approvals,
                    "dismissed_clarifications": report.dismissed_clarifications,
                    "mission": mission,
                }),
            )
            .with_mission_id(Some(mission.id.clone())),
        );
    }
}

/// Runs the full deterministic daemon startup recovery sweep (DB sweep + event emission).
#[cfg_attr(not(test), allow(dead_code))]
pub fn recover_interrupted_on_boot(rt: &AgentRuntime) -> Result<MissionRecoveryReport> {
    let report = sweep_interrupted_state_on_boot(rt)?;
    emit_recovery_events(rt, &report);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::EventBus;
    use crate::db::missions::NewMissionParams;
    use crate::db::Database;
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use crate::mcp_store::McpStore;
    use crate::wiki::KnowledgeBase;
    use async_trait::async_trait;
    use jarvis_core::{
        AutonomyTier, HarnessCapabilities, HarnessToolSummary, JarvisConfig, MissionBudget,
        MissionMode, MissionSource, MissionStatus,
    };
    use std::sync::Arc;
    use tokio::sync::mpsc;
    use uuid::Uuid;

    struct NoopHarness;

    #[async_trait]
    impl AgentHarness for NoopHarness {
        fn name(&self) -> &str {
            "noop"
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

    #[test]
    fn split_boot_recovery_sweeps_db_before_emitting_to_late_subscriber() {
        let dir = std::env::temp_dir().join(format!("jarvis-recovery-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 8));
        let mcp = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("kb")).unwrap());
        let rt = AgentRuntime::new(
            JarvisConfig::default(),
            Arc::clone(&db),
            Arc::clone(&bus),
            Arc::new(NoopHarness),
            mcp,
            kb,
            Vec::new(),
        );

        let mission = db
            .create_mission(NewMissionParams {
                title: "Boot Recovery Test".to_string(),
                goal: "Test".to_string(),
                mode: MissionMode::Single,
                status: MissionStatus::Running,
                source: MissionSource::Chat,
                source_ref: None,
                idempotency_key: None,
                owner_agent_id: "jarvis".to_string(),
                coordinator_thread_id: None,
                swarm_id: None,
                working_directory: None,
                model: None,
                autonomy_tier: AutonomyTier::Execute,
                priority: "normal".to_string(),
                budget: MissionBudget::default(),
                correlation_id: "corr-boot-1".to_string(),
                metadata: json!({}),
            })
            .unwrap();

        // Phase 1: DB sweep happens before NotificationRouter subscribes
        let report = sweep_interrupted_state_on_boot(&rt).expect("sweep");
        assert_eq!(report.recovered_missions.len(), 1);
        assert_eq!(report.recovered_missions[0].id, mission.id);
        assert_eq!(
            db.get_mission(&mission.id).unwrap().unwrap().status,
            MissionStatus::Interrupted
        );

        // Attach subscriber AFTER DB sweep (mirroring NotificationRouter::spawn)
        let mut rx = bus.subscribe_durable();

        // Phase 2: emit recovery events -> subscriber receives MissionRecovered!
        emit_recovery_events(&rt, &report);
        let ev = rx.try_recv().expect("subscriber must receive MissionRecovered");
        assert_eq!(ev.kind, EventKind::MissionRecovered);
        assert_eq!(ev.mission_id.as_deref(), Some(mission.id.as_str()));
        assert_eq!(ev.correlation.correlation_id, "corr-boot-1");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
