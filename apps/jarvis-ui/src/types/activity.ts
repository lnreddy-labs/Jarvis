import type { MessageRecord, ThreadRecord } from "./chat";
import type { BusEvent } from "./events";
import type { MissionUsageBreakdown } from "./missions";

export type UsageRange = "today" | "7d" | "30d" | "all";

export interface ApprovalRecord {
  id: string;
  run_id: string;
  thread_id: string;
  parent_thread_id?: string | null;
  mission_id?: string | null;
  correlation_id?: string | null;
  agent_id: string;
  tool_name: string;
  tool_args: unknown;
  original_args?: unknown;
  reason: string;
  status: "pending" | "approved" | "rejected" | "expired";
  decision_note?: string | null;
  created_at: string;
  decided_at?: string | null;
}

export interface ClarificationRecord {
  id: string;
  run_id: string;
  thread_id: string;
  parent_thread_id?: string | null;
  parent_run_id?: string | null;
  mission_id?: string | null;
  correlation_id: string;
  agent_id: string;
  agent_name: string;
  question: string;
  context?: string | null;
  options: string[];
  options_json?: string | null;
  recommended_index?: number | null;
  remember_key?: string | null;
  status: "pending" | "answered" | "dismissed";
  answer?: string | null;
  remembered?: boolean;
  created_at: string;
  answered_at?: string | null;
}

export interface ContextUsageSnapshot {
  current_tokens: number;
  token_limit: number;
  messages_length: number;
  system_tokens?: number | null;
  conversation_tokens?: number | null;
  tool_definitions_tokens?: number | null;
  updated_at?: string | null;
}

export interface ModelUsageBreakdown {
  model: string;
  is_byok?: boolean;
  calls: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  reasoning_tokens: number;
  total_tokens: number;
  premium_requests?: number | null;
  ai_credits?: number | null;
}

export interface UsageSummary {
  calls: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  reasoning_tokens: number;
  total_tokens: number;
  subagent_tokens?: number;
  subagent_calls?: number;
  premium_requests?: number | null;
  ai_credits?: number | null;
  ai_credits_status?: "complete" | "partial" | "unavailable" | string | null;
  has_byok?: boolean;
  has_copilot?: boolean;
  by_model?: ModelUsageBreakdown[];
}

export interface ThreadUsageResponse {
  thread_id: string;
  summary: UsageSummary;
  context?: ContextUsageSnapshot | null;
}

export interface AccountQuotaSnapshotRecord {
  key: string;
  label: string;
  is_unlimited: boolean;
  entitlement_requests: number;
  used_requests: number;
  remaining_percentage: number;
  overage: number;
  overage_allowed: boolean;
  usage_allowed_when_exhausted: boolean;
  reset_date?: string | null;
}

export interface AccountQuotaResponse {
  available: boolean;
  mode: "github" | "byok" | "mock" | "unavailable" | string;
  note?: string | null;
  snapshots: AccountQuotaSnapshotRecord[];
  fetched_at: string;
}

export interface AgentUsageBreakdown {
  agent_id: string;
  agent_name: string;
  runs: number;
  calls: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  reasoning_tokens: number;
  total_tokens: number;
  premium_requests?: number | null;
  ai_credits?: number | null;
}

export interface DailyUsageBucket {
  date: string;
  calls: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  total_tokens: number;
  premium_requests?: number | null;
  ai_credits?: number | null;
}

export interface ThreadUsageRankItem {
  thread_id: string;
  title: string;
  agent_id: string;
  agent_name: string;
  calls: number;
  total_tokens: number;
  cache_read_tokens: number;
  premium_requests?: number | null;
  ai_credits?: number | null;
  last_used_at: string;
}

export interface GlobalUsageResponse {
  range: UsageRange | string;
  summary: UsageSummary;
  runs: number;
  active_threads: number;
  by_agent: AgentUsageBreakdown[];
  by_day: DailyUsageBucket[];
  top_threads: ThreadUsageRankItem[];
  by_mission?: MissionUsageBreakdown[];
}

export interface RunRecord {
  id: string;
  agent_id: string;
  thread_id: string;
  mission_id?: string | null;
  mission_step_id?: string | null;
  correlation_id: string;
  parent_run_id?: string | null;
  hop_count?: number;
  trigger_source: string;
  dry_run?: boolean;
  prompt?: string | null;
  status:
    | "running"
    | "waiting_approval"
    | "waiting_input"
    | "waiting_auth"
    | "interrupted"
    | "completed"
    | "canceled"
    | "failed";
  steps_taken: number;
  duration_ms?: number | null;
  usage?: UsageSummary | null;
  error?: string | null;
  started_at: string;
  finished_at?: string | null;
}

export type A2ATaskState =
  | "submitted"
  | "working"
  | "input-required"
  | "completed"
  | "canceled"
  | "failed";

export interface A2ATaskStep {
  id: string;
  label: string;
  status: "running" | "ok" | "err" | "waiting";
  tool_name?: string;
  started_at: string;
  finished_at?: string | null;
}

export interface A2ATaskRecord {
  id: string;
  protocol: "a2a/1.0";
  correlation_id: string;
  parent_run_id: string | null;
  parent_thread_id: string | null;
  child_run_id: string | null;
  from_agent: string;
  to_agent: string;
  to_agent_name: string;
  target_thread_id: string;
  task: string;
  state: A2ATaskState;
  status_message: string;
  steps: A2ATaskStep[];
  pending_approval_id?: string | null;
  created_at: string;
  updated_at: string;
  finished_at?: string | null;
}

export interface A2AAgentCard {
  id: string;
  name: string;
  description: string;
  version: string;
  protocolVersion: string;
  url: string;
  capabilities: {
    streaming: boolean;
    pushNotifications: boolean;
    stateTransitionHistory: boolean;
  };
  skills: Array<{
    id: string;
    name: string;
    description: string;
    tags: string[];
  }>;
}

export interface CorrelationTrace {
  correlation_id: string;
  mission_id?: string | null;
  title?: string;
  agent_id?: string;
  agent_name?: string;
  status?: string;
  has_runs?: boolean;
  dry_run?: boolean;
  thread_id?: string | null;
  duration_ms?: number | null;
  usage?: UsageSummary | null;
  started_at: string;
  max_hop: number;
  run_count: number;
  runs: RunRecord[];
  events: BusEvent[];
}

export interface EvaluatorMetrics {
  total_runs: number;
  completed: number;
  failed: number;
  waiting_approval: number;
  dry_runs: number;
  avg_duration_ms: number;
  approval_rate_pct: number | null;
  decided_approvals: number;
  semantic_memories: number;
  active_standing_rules: number;
  per_agent: Array<{
    agent_id: string;
    name: string;
    total_runs: number;
    completed: number;
    failed: number;
    avg_steps: number;
  }>;
}

export type SubagentStatus = "running" | "completed" | "failed" | "canceled";

export interface SubagentToolCallRecord {
  tool_call_id: string;
  tool_name: string;
  arguments: unknown;
  status: "running" | "completed" | "failed" | string;
  result_preview?: string | null;
  error?: string | null;
  started_at: string;
  finished_at?: string | null;
}

export interface SubagentRunRecord {
  id: string;
  subagent_id: string;
  run_id: string;
  thread_id: string;
  parent_subagent_id?: string | null;
  tool_call_id?: string | null;
  name: string;
  display_name: string;
  agent_type?: string | null;
  execution_mode?: string | null;
  model?: string | null;
  description?: string | null;
  prompt?: string | null;
  status: SubagentStatus | string;
  tool_calls: SubagentToolCallRecord[];
  output_text?: string | null;
  reasoning_text?: string | null;
  error?: string | null;
  total_tool_calls: number;
  total_tokens?: number | null;
  usage?: UsageSummary | null;
  duration_ms?: number | null;
  started_at: string;
  finished_at?: string | null;
}

export interface RunAuditBundle {
  exported_at: string;
  run: RunRecord;
  thread?: ThreadRecord | null;
  messages: MessageRecord[];
  approvals: ApprovalRecord[];
  clarifications: ClarificationRecord[];
  events: BusEvent[];
  subagents: SubagentRunRecord[];
}

export interface TestEventRequest {
  topic: string;
  source?: string;
  payload?: Record<string, unknown>;
}

export interface TestEventResponse {
  published: boolean;
  event_id: string;
  topic: string;
  matched_agents: string[];
}

export interface WebhookRecipeItem {
  id: string;
  label: string;
  source: string;
  topic_pattern: string;
  url: string;
  sample_payload: Record<string, unknown>;
}

export interface EventRecipesResponse {
  bind_addr: string;
  inbox_secret_required: boolean;
  inbox_secret_header: string;
  recipes: WebhookRecipeItem[];
  active_event_agents: string[];
  active_watch_agents: string[];
}
