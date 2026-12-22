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
    CustomTopic,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusEvent {
    pub id: String,
    pub topic: String,
    pub kind: EventKind,
    pub agent_id: Option<String>,
    pub thread_id: Option<String>,
    pub run_id: Option<String>,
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
            topic: topic.into(),
            kind,
            agent_id,
            thread_id,
            run_id,
            correlation,
            payload,
            created_at: Utc::now(),
        }
    }
}
