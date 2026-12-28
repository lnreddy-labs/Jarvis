import type { ApprovalRecord, ClarificationRecord, RunRecord } from "./activity";
import type { TaskRecord } from "./home";
import type { AutonomyTier } from "./policy";
import type { ThreadAgentMode, ThreadPermissionMode } from "./chat";
import type { SpecialistArchetype } from "./workforce";

export type TriggerSpec =
  | { type: "cron"; expression: string }
  | { type: "interval"; every_secs: number }
  | { type: "event"; topic: string }
  | { type: "watch-folder"; path: string; patterns?: string[]; debounce_secs?: number | null }
  | { type: "once"; run_at: string }
  | { type: "manual" };

export type MissionMode = "single" | "swarm";

export type MissionStatus =
  | "queued"
  | "running"
  | "waiting_approval"
  | "waiting_input"
  | "paused_budget"
  | "interrupted"
  | "completed"
  | "failed"
  | "canceled";

export type MissionSource = "chat" | "automation" | "inbox" | "task" | "api" | "manual";

export type BudgetProfile = "quick" | "standard" | "deep" | "custom";

export type BudgetDimension =
  | "tokens"
  | "tool_calls"
  | "wall_clock_secs"
  | "ai_credits"
  | "premium_requests"
  | "workers";

export interface MissionBudget {
  profile?: BudgetProfile | string | null;
  max_tokens?: number | null;
  max_tool_calls?: number | null;
  max_wall_clock_secs?: number | null;
  max_workers?: number | null;
  max_ai_credits?: number | null;
  max_premium_requests?: number | null;
  warn_threshold_pct?: number;
}

export type BudgetPresetsMap = Record<string, MissionBudget>;

export interface BudgetBreachInfo {
  dimension: BudgetDimension;
  limit: number;
  observed: number;
  run_id?: string | null;
  triggered_at: string;
}

export interface MissionUsageSnapshot {
  calls: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  reasoning_tokens: number;
  total_tokens: number;
  tool_calls: number;
  elapsed_active_ms: number;
  ai_credits?: number | null;
  premium_requests?: number | null;
  active_workers: number;
  total_workers_spawned: number;
}

export type MissionStepKind = "plan" | "turn" | "worker" | "review" | "gate";

export type MissionStepStatus =
  | "pending"
  | "running"
  | "waiting_approval"
  | "waiting_input"
  | "paused_budget"
  | "interrupted"
  | "completed"
  | "failed"
  | "canceled";

export interface MissionStepRecord {
  id: string;
  mission_id: string;
  step_index: number;
  step_kind: MissionStepKind;
  title: string;
  agent_id: string;
  roster_name?: string | null;
  archetype?: SpecialistArchetype | string | null;
  status: MissionStepStatus;
  thread_id?: string | null;
  run_id?: string | null;
  swarm_worker_id?: string | null;
  model?: string | null;
  tool_calls_count: number;
  summary?: string | null;
  error?: string | null;
  started_at?: string | null;
  finished_at?: string | null;
  created_at: string;
  updated_at: string;
}

export type DeliverableKind =
  | "markdown_report"
  | "file_artifact"
  | "git_diff"
  | "wiki_page"
  | "pr_review"
  | "external_link"
  | "json_data"
  | "table_csv";

export type DeliverableStatus = "draft" | "ready" | "approved" | "superseded" | "archived";

export interface MissionDeliverable {
  id: string;
  mission_id: string;
  step_id?: string | null;
  run_id?: string | null;
  thread_id?: string | null;
  agent_id?: string | null;
  kind: DeliverableKind | string;
  title: string;
  summary?: string | null;
  content?: string | null;
  file_path?: string | null;
  uri?: string | null;
  mime_type?: string | null;
  size_bytes?: number | null;
  checksum_sha256?: string | null;
  status: DeliverableStatus | string;
  metadata?: Record<string, unknown>;
  created_at: string;
  updated_at: string;
}

export interface MissionEventRecord {
  id: string;
  mission_id: string;
  seq: number;
  kind: string;
  actor: string;
  from_status?: MissionStatus | null;
  to_status?: MissionStatus | null;
  run_id?: string | null;
  step_id?: string | null;
  summary: string;
  payload?: Record<string, unknown>;
  created_at: string;
}

export interface MissionRecord {
  id: string;
  title: string;
  goal: string;
  mode: MissionMode;
  status: MissionStatus;
  source: MissionSource | string;
  source_ref?: string | null;
  idempotency_key?: string | null;
  owner_agent_id: string;
  coordinator_thread_id?: string | null;
  swarm_id?: string | null;
  working_directory?: string | null;
  model?: string | null;
  autonomy_tier: AutonomyTier;
  priority: string;
  budget: MissionBudget;
  usage: MissionUsageSnapshot;
  resumed_at?: string | null;
  pause_reason?: string | null;
  budget_breach?: BudgetBreachInfo | null;
  summary?: string | null;
  error?: string | null;
  correlation_id: string;
  metadata?: Record<string, unknown>;
  step_count: number;
  completed_step_count: number;
  deliverable_count: number;
  pending_approval_count: number;
  pending_clarification_count: number;
  created_at: string;
  updated_at: string;
  started_at?: string | null;
  finished_at?: string | null;
}

export interface MissionDetailResponse {
  mission: MissionRecord;
  steps: MissionStepRecord[];
  runs: RunRecord[];
  deliverables: MissionDeliverable[];
  events: MissionEventRecord[];
  swarm?: SwarmDetailResponse | null;
  pending_approvals: ApprovalRecord[];
  pending_clarifications: ClarificationRecord[];
  linked_tasks: TaskRecord[];
}

export interface CreateMissionRequest {
  title?: string | null;
  goal: string;
  mode?: MissionMode;
  source?: MissionSource;
  source_ref?: string | null;
  idempotency_key?: string | null;
  owner_agent_id?: string | null;
  coordinator_thread_id?: string | null;
  working_directory?: string | null;
  model?: string | null;
  autonomy_tier?: AutonomyTier;
  priority?: string;
  budget?: MissionBudget;
  workers?: AddSwarmWorkerRequest[];
  task_ids?: string[];
  auto_start?: boolean;
  metadata?: Record<string, unknown>;
}

export interface CreateMissionResponse {
  mission: MissionRecord;
  deduplicated?: boolean;
}

export interface UpdateMissionRequest {
  title?: string;
  priority?: string;
  working_directory?: string;
  model?: string;
  autonomy_tier?: AutonomyTier;
  budget?: MissionBudget;
}

export interface PromoteThreadToMissionRequest {
  title?: string | null;
  goal?: string | null;
  mode?: MissionMode;
  owner_agent_id?: string | null;
  budget?: MissionBudget;
  workers?: AddSwarmWorkerRequest[];
  auto_start?: boolean;
}

export interface ResumeMissionRequest {
  instruction?: string | null;
  budget_override?: MissionBudget | null;
  retry_interrupted_steps?: boolean;
}

export interface CancelMissionRequest {
  reason?: string | null;
}

export interface FailMissionRequest {
  reason?: string | null;
  error?: string | null;
}

export interface CompleteMissionRequest {
  summary?: string | null;
  accept_partial?: boolean;
}

export type UpdateMissionBudgetRequest = MissionBudget;

export interface MissionUsageBreakdown {
  mission_id: string;
  title: string;
  status: MissionStatus | string;
  owner_agent_id: string;
  runs: number;
  calls: number;
  total_tokens: number;
  tool_calls: number;
  ai_credits?: number | null;
  premium_requests?: number | null;
  budget_paused_count: number;
  last_used_at?: string | null;
  updated_at?: string | null;
}

// ---------------------------------------------------------------------------
// Swarms (Multi-worker execution substrate)
// ---------------------------------------------------------------------------

export type SwarmWorkspaceMode = "inherit" | "worktree";
export type SwarmWorkerStatus = "waiting" | "working" | "blocked" | "done" | "error" | "stopped";
export type SwarmMessageKind = "brief" | "update" | "done" | "review" | "user_steer";
export type SwarmStatus = "active" | "paused" | "completed" | "failed";

export interface SwarmWorkerRecord {
  id: string;
  swarm_id: string;
  roster_name: string;
  agent_id: string;
  archetype?: SpecialistArchetype | string | null;
  role: string;
  model?: string | null;
  workspace_mode: SwarmWorkspaceMode | string;
  worktree_path?: string | null;
  base_commit_sha?: string | null;
  status: SwarmWorkerStatus | string;
  thread_id: string;
  active_run_id?: string | null;
  last_seen_seq: number;
  last_summary?: string | null;
  created_at: string;
  updated_at: string;
}

export interface SwarmMessageRecord {
  id: string;
  swarm_id: string;
  seq: number;
  sender: string;
  mentions: string[];
  content: string;
  kind: SwarmMessageKind | string;
  created_at: string;
}

export interface SwarmRecord {
  id: string;
  mission_id?: string | null;
  title: string;
  goal: string;
  status: SwarmStatus | string;
  coordinator_thread_id?: string | null;
  working_directory?: string | null;
  workers: SwarmWorkerRecord[];
  message_count: number;
  created_at: string;
  updated_at: string;
}

export interface SwarmDetailResponse {
  swarm: SwarmRecord;
  messages: SwarmMessageRecord[];
}

export interface AddSwarmWorkerRequest {
  roster_name: string;
  agent_id?: string | null;
  archetype?: SpecialistArchetype | string | null;
  role?: string | null;
  model?: string | null;
  workspace_mode?: SwarmWorkspaceMode | string | null;
  brief?: string | null;
}

export interface CreateSwarmRequest {
  title?: string | null;
  goal: string;
  working_directory?: string | null;
  coordinator_thread_id?: string | null;
  workers?: AddSwarmWorkerRequest[];
  auto_start_coordinator?: boolean;
}

export interface PostSwarmMessageRequest {
  sender?: string | null;
  content: string;
  kind?: SwarmMessageKind | string | null;
}

export interface UpdateSwarmStatusRequest {
  status: SwarmStatus | string;
}

export interface SwarmWorktreeDiffResponse {
  swarm_id: string;
  worker_id: string;
  roster_name: string;
  worktree_path: string;
  changed_files: string[];
  stat: string;
  diff: string;
  has_changes: boolean;
}

export interface MergeSwarmWorktreeRequest {
  commit_message?: string | null;
  cleanup_worktree?: boolean;
}

export interface MergeSwarmWorktreeResponse {
  merged: boolean;
  commit_sha?: string | null;
  summary: string;
  conflicts: string[];
}

export interface UpdateSwarmWorkerModelRequest {
  model: string;
  reason?: string | null;
  resume?: boolean;
}

// ---------------------------------------------------------------------------
// Automations / Schedules
// ---------------------------------------------------------------------------

export interface AutomationRunSummary {
  id: string;
  thread_id: string;
  trigger_source: string;
  status: RunRecord["status"];
  steps_taken: number;
  error: string | null;
  started_at: string;
  finished_at: string | null;
  duration_ms: number | null;
}

export interface AutomationRecord {
  id: string;
  name: string;
  version: string;
  description: string;
  enabled: boolean;
  instructions: string;
  triggers: TriggerSpec[];
  provider: string | null;
  model: string | null;
  working_directory: string | null;
  permission_mode: ThreadPermissionMode | string;
  agent_mode: ThreadAgentMode | string;
  fresh_thread_per_run: boolean;
  max_steps: number;
  mcp_servers: string[];
  tools: string[];
  next_run_at: string | null;
  last_run: AutomationRunSummary | null;
  recent_runs: AutomationRunSummary[];
  total_runs: number;
  failed_runs: number;
  active_run_id: string | null;
  archived?: boolean;
  archived_at?: string | null;
  is_one_time?: boolean;
}

export interface UpsertAutomationRequest {
  id?: string;
  name: string;
  description: string;
  enabled: boolean;
  instructions: string;
  triggers: TriggerSpec[];
  working_directory?: string | null;
  permission_mode?: ThreadPermissionMode | string;
  agent_mode?: ThreadAgentMode | string;
  fresh_thread_per_run?: boolean;
  model?: string | null;
  mcp_servers: string[];
  max_steps?: number;
  archived?: boolean;
}
