export type EventKind =
  | "agent_triggered"
  | "agent_run_started"
  | "agent_run_completed"
  | "agent_run_failed"
  | "agent_run_canceled"
  | "agent_waiting_for_auth"
  | "message_posted"
  | "message_delta"
  | "assistant_stream_delta"
  | "reasoning_delta"
  | "tool_call_started"
  | "tool_call_completed"
  | "approval_requested"
  | "approval_decided"
  | "clarification_requested"
  | "clarification_answered"
  | "subagent_event"
  | "swarm_created"
  | "swarm_updated"
  | "swarm_worker_updated"
  | "swarm_message_posted"
  | "mission_created"
  | "mission_updated"
  | "mission_step_updated"
  | "mission_deliverable_created"
  | "mission_deliverable_updated"
  | "mission_usage_updated"
  | "mission_budget_warning"
  | "mission_budget_exceeded"
  | "mission_recovered"
  | "specialist_updated"
  | "policy_decision_recorded"
  | "usage_updated"
  | "context_updated"
  | "a2a_task_updated"
  | "notification_dispatched"
  | "inbox_event_received"
  | "task_updated"
  | "task_reminder_due"
  | "custom_topic"
  | (string & {});

export interface BusEvent {
  id: string;
  topic: string;
  kind: EventKind;
  agent_id?: string | null;
  thread_id?: string | null;
  run_id?: string | null;
  mission_id?: string | null;
  correlation: {
    correlation_id: string;
    hop_count: number;
    causation_event_id?: string | null;
  };
  payload: unknown;
  created_at: string;
}
