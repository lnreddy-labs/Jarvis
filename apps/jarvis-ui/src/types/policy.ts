export type AutonomyTier = "observe" | "recommend" | "execute";

export type ActionCategory =
  | "read"
  | "memory_write"
  | "wiki_write"
  | "playbook_write"
  | "workspace_write"
  | "host_write"
  | "shell_exec"
  | "network_fetch"
  | "mcp_read"
  | "mcp_write"
  | "external_notify"
  | "control_plane_read"
  | "control_plane_mutate"
  | "control_plane_destructive"
  | "worktree_merge";

export type RiskLevel = "low" | "medium" | "high" | "critical";

export type PolicyAllowSource =
  | "read_only"
  | "tier_default"
  | "agent_auto_approve"
  | "session_grant"
  | { standing_rule: { rule_id: string } };

/**
 * Standing trust rule record (Phase 3 schema, also compatible with legacy
 * StandingRule rows where tool_name/scope may be present).
 */
export interface StandingRuleRecord {
  id: string;
  agent_id?: string | null;
  tool_pattern?: string;
  tool_name?: string;
  scope?: string;
  category?: ActionCategory | string | null;
  resource_pattern?: string | null;
  max_risk?: RiskLevel;
  enabled?: boolean;
  note?: string | null;
  created_at: string;
  expires_at?: string | null;
  last_matched_at?: string | null;
  match_count?: number;
}

/** Backward-compatible alias used by ApprovalQueue and RightPanel. */
export type StandingRule = StandingRuleRecord;

export interface CreateStandingRuleRequest {
  agent_id?: string | null;
  tool_pattern: string;
  category?: ActionCategory | string | null;
  resource_pattern?: string | null;
  max_risk?: RiskLevel;
  ttl_hours?: number | null;
  note?: string | null;
}

export interface UpdateStandingRuleRequest {
  enabled?: boolean;
  tool_pattern?: string;
  resource_pattern?: string | null;
  max_risk?: RiskLevel;
  note?: string | null;
  expires_at?: string | null;
}

export type PolicyDecisionOutcome = "allow" | "require_approval" | "deny";

export type PolicyDecision =
  | {
      outcome: "allow";
      source?: PolicyAllowSource;
      audit_note?: string | null;
    }
  | {
      outcome: "require_approval";
      reason?: string | null;
      risk?: RiskLevel;
      category?: ActionCategory | string;
    }
  | {
      outcome: "deny";
      reason?: string | null;
      code?: string;
    };

export interface AutonomyDecisionAuditRecord {
  id?: string;
  agent_id: string;
  mission_id?: string | null;
  run_id?: string | null;
  tool_name: string;
  category?: ActionCategory | string;
  decision: PolicyDecisionOutcome;
  raw_decision?: PolicyDecision;
  reason?: string | null;
  created_at: string;
}
