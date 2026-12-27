use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CorrelationContext {
    pub correlation_id: String,
    pub hop_count: u8,
    pub causation_event_id: Option<String>,
}

impl CorrelationContext {
    pub fn root() -> Self {
        Self {
            correlation_id: Uuid::new_v4().to_string(),
            hop_count: 0,
            causation_event_id: None,
        }
    }

    pub fn next_hop(&self, parent_event_id: &str) -> Self {
        Self {
            correlation_id: self.correlation_id.clone(),
            hop_count: self.hop_count.saturating_add(1),
            causation_event_id: Some(parent_event_id.to_string()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    AgentTriggered,
    AgentRunStarted,
    AgentRunCompleted,
    AgentRunFailed,
    AgentRunCanceled,
    AgentWaitingForAuth,
    MessagePosted,
    MessageDelta,
    ReasoningDelta,
    ToolCallStarted,
    ToolCallCompleted,
    ApprovalRequested,
    ApprovalDecided,
    ClarificationRequested,
    ClarificationAnswered,
    SubagentEvent,
    SkillsLoaded,
    SkillInvoked,
    SwarmCreated,
    SwarmUpdated,
    SwarmWorkerUpdated,
    SwarmMessagePosted,
    UsageUpdated,
    ContextUpdated,
    NotificationDispatched,
    InboxEventReceived,
    TaskUpdated,
    TaskReminderDue,
    MissionCreated,
    MissionUpdated,
    MissionStepUpdated,
    MissionDeliverableCreated,
    MissionDeliverableUpdated,
    MissionUsageUpdated,
    MissionBudgetWarning,
    MissionBudgetExceeded,
    MissionRecovered,
    SpecialistUpdated,
    PolicyDecisionRecorded,
    ContinuitySignalIngested,
    ContinuityMemoryUpdated,
    ContinuitySnapshotRefreshed,
    BrowserHandoffRequested,
    CustomTopic,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusEvent {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<i64>,
    pub topic: String,
    pub kind: EventKind,
    pub agent_id: Option<String>,
    pub thread_id: Option<String>,
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
    pub correlation: CorrelationContext,
    pub payload: Value,
    pub created_at: DateTime<Utc>,
}

impl BusEvent {
    pub fn new(
        topic: impl Into<String>,
        kind: EventKind,
        agent_id: Option<String>,
        thread_id: Option<String>,
        run_id: Option<String>,
        correlation: CorrelationContext,
        payload: Value,
    ) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            seq: None,
            topic: topic.into(),
            kind,
            agent_id,
            thread_id,
            run_id,
            mission_id: None,
            correlation,
            payload,
            created_at: Utc::now(),
        }
    }

    pub fn with_mission_id(mut self, mission_id: Option<String>) -> Self {
        self.mission_id = mission_id;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn event_kinds_and_bus_event_mission_id_serialize_compatibly() {
        for (kind, expected) in [
            (EventKind::MissionCreated, "mission_created"),
            (EventKind::MissionUpdated, "mission_updated"),
            (EventKind::MissionStepUpdated, "mission_step_updated"),
            (EventKind::MissionDeliverableCreated, "mission_deliverable_created"),
            (EventKind::MissionDeliverableUpdated, "mission_deliverable_updated"),
            (EventKind::MissionUsageUpdated, "mission_usage_updated"),
            (EventKind::MissionBudgetWarning, "mission_budget_warning"),
            (EventKind::MissionBudgetExceeded, "mission_budget_exceeded"),
            (EventKind::MissionRecovered, "mission_recovered"),
            (EventKind::SpecialistUpdated, "specialist_updated"),
            (EventKind::PolicyDecisionRecorded, "policy_decision_recorded"),
            (
                EventKind::ContinuitySignalIngested,
                "continuity_signal_ingested",
            ),
            (
                EventKind::ContinuityMemoryUpdated,
                "continuity_memory_updated",
            ),
            (
                EventKind::ContinuitySnapshotRefreshed,
                "continuity_snapshot_refreshed",
            ),
            (
                EventKind::BrowserHandoffRequested,
                "browser_handoff_requested",
            ),
        ] {
            assert_eq!(serde_json::to_value(&kind).unwrap(), json!(expected));
            let parsed: EventKind = serde_json::from_value(json!(expected)).unwrap();
            assert_eq!(parsed, kind);
        }

        let plain = BusEvent::new(
            "test.topic",
            EventKind::CustomTopic,
            None,
            None,
            None,
            CorrelationContext::root(),
            json!({}),
        );
        let plain_val = serde_json::to_value(&plain).unwrap();
        assert!(plain_val.get("mission_id").is_none());
        assert!(plain_val.get("seq").is_none());

        let mut with_m = plain.with_mission_id(Some("m-1".into()));
        with_m.seq = Some(42);
        let with_m_val = serde_json::to_value(&with_m).unwrap();
        assert_eq!(with_m_val["mission_id"], json!("m-1"));
        assert_eq!(with_m_val["seq"], json!(42));
        let roundtrip: BusEvent = serde_json::from_value(with_m_val).unwrap();
        assert_eq!(roundtrip.seq, Some(42));
    }
}
