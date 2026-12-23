import type { MissionBudget, TriggerSpec } from "./missions";
import type { AutonomyTier } from "./policy";

export type SpecialistArchetype =
  | "engineer"
  | "researcher"
  | "sentinel"
  | "analyst"
  | "custom";

export interface MemoryScopeConfig {
  read_scopes: string[];
  write_scope?: string | null;
  wiki_read: boolean;
  wiki_write_prefixes: string[];
  playbook_enabled: boolean;
  playbook_path?: string | null;
  proactive_recall?: boolean | null;
}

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
  // Additive Phase 2–4 workforce extensions
  archetype?: SpecialistArchetype | string | null;
  autonomy_tier?: AutonomyTier | null;
  default_budget?: MissionBudget | null;
  memory_scope?: MemoryScopeConfig | null;
  tags?: string[];
  draft?: boolean;
  last_dry_run_at?: string | null;
  last_dry_run_passed?: boolean | null;
  last_run_at?: string | null;
  active_mission_count?: number;
}

export type SpecialistSummary = AgentSummary;

export interface AgentRawResponse {
  id: string;
  raw: string;
  meta: AgentSummary & { max_steps?: number };
  runbook?: string;
}

export interface SpecialistTemplateRecord {
  id: SpecialistArchetype | string;
  label: string;
  description: string;
  default_autonomy_tier: AutonomyTier;
  default_budget: MissionBudget;
  recommended_tools: string[];
  recommended_mcp_servers?: string[];
  template_markdown?: string;
}

export interface DraftSpecialistRequest {
  id?: string | null;
  name: string;
  description: string;
  archetype?: SpecialistArchetype;
  autonomy_tier?: AutonomyTier;
  instructions: string;
  model?: string | null;
  mcp_servers?: string[];
  tools?: string[];
  triggers?: TriggerSpec[];
  default_budget?: MissionBudget | null;
  memory_scope?: Partial<MemoryScopeConfig> | null;
  tags?: string[];
  allow_one_time_specialist?: boolean;
}

export interface DraftSpecialistResponse {
  status?: "drafted" | "duplicate_detected" | string;
  id?: string;
  existing_id?: string | null;
  archived?: boolean;
  sprawl_warning?: string | null;
  recommendation?: string | null;
  agent?: AgentSummary | null;
  raw?: string | null;
}

export interface DryRunSpecialistRequest {
  prompt?: string | null;
}

export interface DryRunReport {
  specialist_id: string;
  run_id: string;
  thread_id: string;
  passed: boolean;
  summary: string;
  observed_tools: string[];
  would_require_approval: string[];
  would_be_denied: string[];
  missing_or_disabled_mcps: string[];
  tokens_used: number;
  duration_ms: number;
  warnings: string[];
}

export interface ActivateSpecialistRequest {
  enable_triggers?: boolean;
  autonomy_tier_override?: AutonomyTier | null;
  note?: string | null;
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
