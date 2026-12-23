//! Phase 2 Deterministic Daemon Restart Recovery (`01-mission-schema.md` §4.4).

use crate::db::missions::MissionRecoveryReport;
use crate::missions::idempotency;
use crate::state::AgentRuntime;
use anyhow::Result;
use jarvis_core::{BusEvent, CorrelationContext, EventKind};
use serde_json::json;
use tracing::{info, warn};

/// Runs the deterministic daemon startup recovery sweep:
/// 1. Atomically sweeps orphaned `running`, `waiting_approval`, `waiting_input`, `waiting_auth`
///    runs & subagent runs -> `interrupted`.
/// 2. Expires zombie `pending` approvals and dismisses zombie `pending` clarifications whose
///    in-memory sidecar RPC handles died on daemon exit.
/// 3. Sweeps orphaned `running` / `waiting_approval` / `waiting_input` missions -> `interrupted`
///    (checkpointing active elapsed time, pausing linked active swarms & stopping working workers,
///    and recording `mission_events(kind='recovered_interrupted')`).
/// 4. Emits durable `EventKind::MissionRecovered` for every swept mission.
/// 5. Prunes expired `idempotency_records`.
pub fn recover_interrupted_on_boot(rt: &AgentRuntime) -> Result<MissionRecoveryReport> {
    let report = rt.db.recover_interrupted_execution_state()?;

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
