export type WorkspaceTab =
  | "today"
  | "chat"
  | "automations"
  | "subagents"
  | "approvals"
  | "traces"
  | "usage"
  | "studio"
  | "memory"
  | "integrations";

export type UsageRange = "today" | "7d" | "30d" | "all";

export interface HealthResponse {
  status: string;
  version: string;
  default_provider: string;
  loaded_agents: number;
  pending_approvals: number;
  uptime_secs: number;
}

export interface ProviderInfo {
  id: string;
  label: string;
  kind: string;
  default_model: string;
  available_models: string[];
  models_live?: boolean;
  configured: boolean;
  active: boolean;
  status_note?: string | null;
}

export interface ProvidersStatusResponse {
  active_provider: string;
  active_model: string;
  active_label: string;
  providers: ProviderInfo[];
}

export type TriggerSpec =
  | { type: "cron"; expression: string }
  | { type: "interval"; every_secs: number }
  | { type: "event"; topic: string }
  | { type: "watch-folder"; path: string; patterns?: string[]; debounce_secs?: number | null }
  | { type: "once"; run_at: string }
  | { type: "manual" };

export interface AgentSummary {
  id: string;
  name: string;
  version: string;
  description: string;
  enabled: boolean;
  provider: string;
  triggers: TriggerSpec[];
  tools: string[];
  mcp_servers: string[];
  archived?: boolean;
  archived_at?: string | null;
  is_one_time?: boolean;
}

export interface AgentRawResponse {
  id: string;
  raw: string;
  meta: AgentSummary & { max_steps?: number };
  runbook?: string;
}

export type ThreadPermissionMode = "manual" | "assisted" | "allow-all";
export type ThreadAgentMode = "interactive" | "plan" | "autopilot";

export interface ThreadRecord {
  id: string;
  agent_id: string;
  title: string;
  status: string;
  harness?: string;
  harness_session_id?: string | null;
  working_directory?: string | null;
  permission_mode?: ThreadPermissionMode | "ask" | "autopilot";
  agent_mode?: ThreadAgentMode;
  enabled_mcp_servers?: string[];
  model?: string | null;
  created_at: string;
  updated_at: string;
}

export interface ThreadWorkspacePatch {
  title?: string;
  working_directory?: string;
  permission_mode?: ThreadPermissionMode;
  agent_mode?: ThreadAgentMode;
  enabled_mcp_servers?: string[];
  model?: string;
}

export interface HarnessToolSummary {
  name: string;
  description: string;
}

export interface HarnessStatusResponse {
  active_harness: string;
  capabilities: {
    filesystem: boolean;
    shell: boolean;
    mcp: boolean;
    subagents: boolean;
    streaming: boolean;
    approvals: boolean;
    clarifications: boolean;
    infinite_sessions: boolean;
  };
  builtin_tools: HarnessToolSummary[];
  default_working_directory: string;
}

export type AttachmentKind = "image" | "file" | "directory" | "pasted_text";

export interface AttachmentRecord {
  id: string;
  kind?: AttachmentKind;
  name?: string;
  label?: string;
  mime_type: string;
  size_bytes?: number;
  path?: string;
  url?: string;
  data_url?: string;
  preview_text?: string;
  line_count?: number;
  source?: string;
}

export type ImageAttachment = AttachmentRecord;

export interface MessageRecord {
  id: string;
  thread_id: string;
  role: string;
  content: string;
  agent_id?: string | null;
  reasoning_text?: string | null;
  tool_name?: string | null;
  tool_args?: unknown;
  attachments?: AttachmentRecord[];
  created_at: string;
}

export interface ApprovalRecord {
  id: string;
  run_id: string;
  thread_id: string;
  parent_thread_id?: string | null;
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

export interface StandingRule {
  id: string;
  agent_id: string;
  tool_name: string;
  scope: "agent_tool";
  created_at: string;
  expires_at: string;
  note?: string | null;
}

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
  correlation: {
    correlation_id: string;
    hop_count: number;
    causation_event_id?: string | null;
  };
  payload: unknown;
  created_at: string;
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
}

export interface RunRecord {
  id: string;
  agent_id: string;
  thread_id: string;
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

export interface ClarificationRecord {
  id: string;
  run_id: string;
  thread_id: string;
  parent_thread_id?: string | null;
  parent_run_id?: string | null;
  correlation_id: string;
  agent_id: string;
  agent_name: string;
  question: string;
  context?: string | null;
  options: string[];
  remember_key?: string | null;
  status: "pending" | "answered" | "dismissed";
  answer?: string | null;
  remembered?: boolean;
  created_at: string;
  answered_at?: string | null;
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

export interface MemoryRecord {
  id: string;
  scope: string;
  key: string;
  value: string;
  embedding_model: string | null;
  embedding_dims?: number;
  created_at: string;
  updated_at: string;
}

export interface MemorySearchMatch {
  entry: MemoryRecord;
  score: number;
  mode: "vector" | "lexical";
}

export interface McpToolInfo {
  name: string;
  description: string;
}

export interface McpIntegration {
  id: string;
  name: string;
  transport_type?: "stdio" | "http" | "sse" | string;
  category: string;
  description: string;
  command: string;
  args: string[];
  url?: string | null;
  env?: Record<string, string>;
  headers?: Record<string, string>;
  cwd?: string | null;
  allowed_tools?: string[];
  timeout_ms?: number | null;
  enabled: boolean;
  status: "connected" | "ready" | "needs_config" | "disabled" | "error";
  last_checked_at: string | null;
  latency_ms?: number | null;
  health_detail: string;
  server_info?: string | null;
  tools?: McpToolInfo[];
  env_vars: string[];
  header_keys?: string[];
}

export interface UpsertMcpServerRequest {
  name: string;
  type?: "stdio" | "http" | "sse";
  command?: string;
  args?: string[];
  url?: string | null;
  headers?: Record<string, string>;
  env?: Record<string, string>;
  cwd?: string | null;
  tools?: string[];
  timeout_ms?: number | null;
  description?: string | null;
  category?: string | null;
  enabled?: boolean;
}

export interface McpConfigResponse {
  path: string;
  raw: string;
}

export interface WikiLinkRef {
  raw_target: string;
  display: string;
  resolved_path: string | null;
  exists: boolean;
}

export interface WikiBacklink {
  path: string;
  title: string;
}

export interface WikiPageSummary {
  path: string;
  layer: "wiki" | "raw" | "meta" | string;
  slug: string;
  title: string;
  category: string;
  summary: string;
  tags: string[];
  source: string | null;
  outbound_links: WikiLinkRef[];
  backlink_count: number;
  word_count: number;
  updated_at: string;
}

export interface WikiPageDetail {
  path: string;
  layer: "wiki" | "raw" | "meta" | string;
  slug: string;
  title: string;
  category: string;
  summary: string;
  tags: string[];
  source: string | null;
  content: string;
  readonly: boolean;
  outbound_links: WikiLinkRef[];
  backlinks: WikiBacklink[];
  word_count: number;
  updated_at: string;
}

export interface WikiStats {
  wiki_count: number;
  raw_count: number;
  total_words: number;
  link_count: number;
  orphan_count: number;
  broken_link_count: number;
}

export interface WikiOverview {
  root_dir: string;
  stats: WikiStats;
  wiki_pages: WikiPageSummary[];
  raw_sources: WikiPageSummary[];
  index_md: string;
  log_md: string;
  schema_md: string;
}

export interface WikiSearchHit {
  path: string;
  layer: string;
  title: string;
  category: string;
  summary: string;
  score: number;
  excerpt: string;
  matched_terms: string[];
}

export interface WikiBrokenLink {
  source_path: string;
  source_title: string;
  target: string;
}

export interface WikiLintReport {
  checked_at: string;
  total_wiki_pages: number;
  total_raw_sources: number;
  broken_links: WikiBrokenLink[];
  orphan_pages: WikiBacklink[];
  stub_pages: WikiBacklink[];
  uncompiled_raw_sources: WikiBacklink[];
  healthy: boolean;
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

export type RightPanelTab = "files" | "browser" | "tasks";

export interface WorkspaceChangedFile {
  path: string;
  status: "M" | "A" | "D" | "U" | "R" | string;
}

export interface WorkspaceEntry {
  name: string;
  rel_path: string;
  is_dir: boolean;
  size: number;
  git_status: string | null;
}

export interface WorkspaceTreeResponse {
  root: string;
  path: string;
  is_git_repo: boolean;
  git_branch: string | null;
  changed_files: WorkspaceChangedFile[];
  entries: WorkspaceEntry[];
}

export interface WorkspaceFileResponse {
  path: string;
  name: string;
  size: number;
  truncated: boolean;
  is_binary: boolean;
  line_count: number;
  content: string;
}

export interface WorkspaceDiffResponse {
  path: string;
  diff: string;
}

export interface BrowserTabInfo {
  id: string;
  title: string;
  url: string;
  ws_debugger_url?: string | null;
}

export interface BrowserStatus {
  running: boolean;
  managed: boolean;
  cdp_endpoint: string;
  browser_binary: string | null;
  profile_dir: string;
  viewport_width: number;
  viewport_height: number;
  tabs: BrowserTabInfo[];
  active_target_id: string | null;
}

export interface ExternalThreadRecord {
  id: string;
  source: string;
  external_id: string;
  thread_id: string;
  run_id?: string | null;
  agent_id: string;
  title?: string | null;
  metadata?: unknown;
  created_at: string;
  updated_at: string;
}

export interface InboxEventRequest {
  external_id?: string | null;
  event_type?: string | null;
  topic?: string | null;
  agent_id?: string | null;
  title?: string | null;
  sender?: string | null;
  message?: string;
  approval_id?: string | null;
  approval_decision?: boolean | null;
  clarification_id?: string | null;
  metadata?: unknown;
  dry_run?: boolean;
}

export interface InboxEventResponse {
  accepted: boolean;
  action: string;
  topic: string;
  correlation_id: string;
  thread_id?: string | null;
  run_id?: string | null;
  agent_id?: string | null;
  external_thread?: ExternalThreadRecord | null;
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

export interface SettingsDaemonInfo {
  version: string;
  bind_addr: string;
  uptime_secs: number;
  active_harness: string;
  agents_dir: string;
  db_path: string;
  mcp_config_path: string;
  knowledge_dir: string;
}

export interface SettingsSecurityInfo {
  redact_secrets_in_logs: boolean;
  api_token_env: string;
  api_token_configured: boolean;
  inbox_secret_env: string;
  inbox_secret_configured: boolean;
  teams_webhook_env: string;
  teams_webhook_configured: boolean;
}

export interface ProviderEnvStatus {
  id: string;
  label: string;
  env_var: string;
  configured: boolean;
  endpoint?: string | null;
  byok_type?: string | null;
}

export interface NotificationsSettings {
  enabled: boolean;
  teams_webhook_url_env: string;
  notify_on_approval: boolean;
  notify_on_clarification: boolean;
  notify_on_auth_required: boolean;
  notify_on_failure: boolean;
  ui_base_url: string;
  quiet_hours_start: number | null;
  quiet_hours_end: number | null;
  weekdays_only: boolean;
  dedup_window_secs: number;
}

export interface SchedulerSettings {
  single_flight_per_agent: boolean;
  quiet_hours_start: number | null;
  quiet_hours_end: number | null;
  weekdays_only: boolean;
  failure_backoff_base_secs: number;
  failure_backoff_max_secs: number;
}

export interface GuardrailsSettings {
  max_event_hops: number;
  default_max_steps: number;
  approval_timeout_secs: number;
}

export interface CopilotAuthStatus {
  is_authenticated: boolean;
  auth_type?: string | null;
  host?: string | null;
  login?: string | null;
  status_message?: string | null;
}

export interface CopilotByokSettings {
  type: "openai" | "azure" | "anthropic" | string;
  wire_api: "completions" | "responses" | string;
  base_url: string;
  api_key_env: string;
  api_key_configured: boolean;
  bearer_token_env?: string | null;
  bearer_token_configured: boolean;
  azure_api_version?: string | null;
}

export interface CopilotSettings {
  mode: "github" | "byok" | string;
  model: string;
  mock_mode: boolean;
  github_token_configured: boolean;
  native_auth?: CopilotAuthStatus | null;
  byok?: CopilotByokSettings | null;
}

export type VoiceSttProvider =
  | "azure_openai"
  | "openai"
  | "gemini"
  | "custom_openai"
  | "local_whisper"
  | "browser"
  | "none"
  | (string & {});

export type VoiceSttProviderPreference =
  | "auto"
  | "azure_openai"
  | "openai"
  | "gemini"
  | "custom_openai"
  | "local_whisper"
  | "browser"
  | (string & {});

export interface VoiceSettings {
  stt_provider: VoiceSttProviderPreference;
  azure_endpoint: string;
  azure_deployment: string;
  azure_api_version: string;
  azure_api_key_env: string;
  azure_api_key_configured: boolean;
  openai_base_url: string;
  openai_stt_model: string;
  openai_api_key_env: string;
  openai_api_key_configured: boolean;
  gemini_base_url: string;
  gemini_stt_model: string;
  gemini_api_key_env: string;
  gemini_api_key_configured: boolean;
  custom_label: string;
  custom_base_url: string;
  custom_stt_model: string;
  custom_api_key_env: string;
  custom_api_key_configured: boolean;
  whisper_cli_path: string | null;
  whisper_model_path: string | null;
  local_whisper_available: boolean;
  auto_send_after_dictation: boolean;
  auto_speak_responses: boolean;
  silence_timeout_ms: number;
  active_provider: string;
  stt_available: boolean;
}

export interface MemoryConfig {
  proactive_wiki_recall: boolean;
  auto_librarian_enabled: boolean;
  librarian_hour_local: number;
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

export interface WikiLibrarianRunResponse {
  triggered: boolean;
  uncompiled_count: number;
  thread_id?: string | null;
  run_id?: string | null;
  message: string;
}

export interface SettingsResponse {
  config_path: string;
  daemon: SettingsDaemonInfo;
  default_working_directory: string;
  copilot: CopilotSettings;
  voice?: VoiceSettings;
  memory?: MemoryConfig;
  notifications: NotificationsSettings;
  scheduler: SchedulerSettings;
  guardrails: GuardrailsSettings;
  security: SettingsSecurityInfo;
  providers_env_status: ProviderEnvStatus[];
}

export interface UpdateSettingsRequest {
  default_working_directory?: string;
  redact_secrets_in_logs?: boolean;
  copilot?: {
    mode?: "github" | "byok";
    model?: string;
    byok?: {
      type?: "openai" | "azure" | "anthropic" | string;
      wire_api?: "completions" | "responses" | string;
      base_url?: string;
      api_key_env?: string;
      bearer_token_env?: string;
      azure_api_version?: string;
    };
  };
  voice?: {
    stt_provider?: VoiceSttProviderPreference;
    azure_endpoint?: string;
    azure_deployment?: string;
    azure_api_version?: string;
    azure_api_key_env?: string;
    openai_base_url?: string;
    openai_stt_model?: string;
    openai_api_key_env?: string;
    gemini_base_url?: string;
    gemini_stt_model?: string;
    gemini_api_key_env?: string;
    custom_label?: string;
    custom_base_url?: string;
    custom_stt_model?: string;
    custom_api_key_env?: string;
    whisper_cli_path?: string | null;
    whisper_model_path?: string | null;
    auto_send_after_dictation?: boolean;
    auto_speak_responses?: boolean;
    silence_timeout_ms?: number;
  };
  notifications?: {
    enabled?: boolean;
    notify_on_approval?: boolean;
    notify_on_clarification?: boolean;
    notify_on_auth_required?: boolean;
    notify_on_failure?: boolean;
    ui_base_url?: string;
    quiet_hours_start?: number;
    quiet_hours_end?: number;
    clear_quiet_hours?: boolean;
    weekdays_only?: boolean;
    dedup_window_secs?: number;
  };
  scheduler?: {
    single_flight_per_agent?: boolean;
    quiet_hours_start?: number;
    quiet_hours_end?: number;
    clear_quiet_hours?: boolean;
    weekdays_only?: boolean;
    failure_backoff_base_secs?: number;
    failure_backoff_max_secs?: number;
  };
  guardrails?: {
    max_event_hops?: number;
    default_max_steps?: number;
    approval_timeout_secs?: number;
  };
  memory?: Partial<MemoryConfig>;
}

export interface NewThreadDefaults {
  permission_mode: ThreadPermissionMode;
  agent_mode: ThreadAgentMode;
}

export type SecretScope = "provider" | "voice" | "mcp" | "notification" | "security" | "custom";
export type SecretSource = "vault" | "env" | "dotenv" | "missing";

export interface SecretSummary {
  name: string;
  scope: SecretScope;
  description: string;
  source: SecretSource;
  configured: boolean;
  stored_in_vault: boolean;
  masked_hint: string | null;
  referenced_by: string[];
  updated_at: string | null;
}

export interface SecretsListResponse {
  backend: string;
  backend_label: string;
  backend_healthy: boolean;
  backend_detail: string;
  scrub_subprocess_env: boolean;
  dotenv_migratable_count: number;
  dotenv_migratable_keys: string[];
  secrets: SecretSummary[];
}

export interface UpsertSecretRequest {
  value: string;
  scope?: SecretScope;
  description?: string;
}

export interface ImportDotenvResponse {
  imported: string[];
  skipped: string[];
  scrubbed_dotenv: boolean;
  dotenv_path: string | null;
}

export interface VoiceStatusResponse {
  stt_available: boolean;
  active_provider: VoiceSttProvider;
  available_providers: string[];
  azure_openai_available?: boolean;
  openai_stt_available: boolean;
  gemini_stt_available: boolean;
  custom_openai_available?: boolean;
  local_whisper_available: boolean;
  default_auto_send: boolean;
  default_auto_speak: boolean;
  silence_timeout_ms: number;
}

export type SwarmWorkspaceMode = "inherit" | "worktree";
export type SwarmWorkerStatus = "waiting" | "working" | "blocked" | "done" | "error" | "stopped";
export type SwarmMessageKind = "brief" | "update" | "done" | "review" | "user_steer";
export type SwarmStatus = "active" | "paused" | "completed" | "failed";

export interface SwarmWorkerRecord {
  id: string;
  swarm_id: string;
  roster_name: string;
  agent_id: string;
  role: string;
  model?: string | null;
  workspace_mode: SwarmWorkspaceMode | string;
  worktree_path?: string | null;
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
}


// ---------------------------------------------------------------------------
// Today command center + Quick Capture (mirrors chief-backend)
// ---------------------------------------------------------------------------

export interface TodayAutomationRunItem {
  run_id: string;
  agent_id: string;
  agent_name: string;
  thread_id: string;
  status: string;
  summary: string;
  started_at: string;
  finished_at?: string | null;
}

export interface TodayUpcomingItem {
  agent_id: string;
  agent_name: string;
  description: string;
  next_run_at?: string | null;
  schedule_label: string;
}

export interface TodayWikiPulseItem {
  path: string;
  title: string;
  category: string;
  summary: string;
  updated_at: string;
}

export interface TodayBriefingDigest {
  available: boolean;
  thread_id?: string | null;
  run_id?: string | null;
  generated_at?: string | null;
  content?: string | null;
}

export type TaskStatus = "todo" | "in_progress" | "waiting" | "done" | "canceled";
export type TaskPriority = "urgent" | "high" | "medium" | "low";

export interface TaskRecord {
  id: string;
  title: string;
  notes: string;
  status: TaskStatus;
  priority: TaskPriority;
  due_at?: string | null;
  remind_at?: string | null;
  reminded_at?: string | null;
  project?: string | null;
  tags: string[];
  notify_teams: boolean;
  source_thread_id?: string | null;
  created_at: string;
  updated_at: string;
  completed_at?: string | null;
}

export interface TaskListSummary {
  open: number;
  overdue: number;
  due_today: number;
  no_due_date: number;
  completed: number;
}

export interface UpdateTaskRequest {
  title?: string;
  notes?: string;
  status?: TaskStatus;
  priority?: TaskPriority;
  due_at?: string;
  remind_at?: string;
  snooze_minutes?: number;
  project?: string;
  tags?: string[];
  notify_teams?: boolean;
}

export interface TodayBriefingResponse {
  generated_at: string;
  pending_approvals: ApprovalRecord[];
  pending_clarifications: ClarificationRecord[];
  recent_runs: TodayAutomationRunItem[];
  upcoming_automations: TodayUpcomingItem[];
  active_swarms: SwarmRecord[];
  recent_wiki_pages: TodayWikiPulseItem[];
  uncompiled_raw_count: number;
  latest_briefing: TodayBriefingDigest;
  pending_tasks?: TaskRecord[];
  task_summary?: TaskListSummary;
}

export interface CaptureToWikiRequest {
  title: string;
  content: string;
  source?: string | null;
  category?: string | null;
  thread_id?: string | null;
  compile?: boolean;
}

export interface CaptureToWikiResponse {
  saved_path: string;
  compiled: boolean;
  compile_thread_id?: string | null;
  compile_run_id?: string | null;
}
