import type {
  A2ATaskRecord,
  AccountQuotaResponse,
  ApprovalRecord,
  BusEvent,
  ClarificationRecord,
  CorrelationTrace,
  CreateStandingRuleRequest,
  EvaluatorMetrics,
  EventRecipesResponse,
  GlobalUsageResponse,
  RunAuditBundle,
  RunRecord,
  StandingRuleRecord,
  SubagentRunRecord,
  TestEventRequest,
  TestEventResponse,
  UpdateStandingRuleRequest,
  UsageRange,
} from "../types/jarvis";
import type { ApiTransport } from "./http";

export interface ApprovalDecisionPayload {
  approved: boolean;
  note?: string;
  scope?: "once" | "session" | "standing";
  edited_args?: Record<string, unknown>;
  grant_rule?: {
    scope: "once" | "session" | "agent_tool" | "standing";
    ttl_hours?: number;
  };
}

export function createActivityApi(http: ApiTransport) {
  return {
    listApprovals(pendingOnly = false): Promise<ApprovalRecord[]> {
      return http.request(`/api/approvals?pending_only=${pendingOnly}`);
    },

    decideApproval(
      approvalId: string,
      payload: ApprovalDecisionPayload
    ): Promise<ApprovalRecord> {
      return http.request(`/api/approvals/${encodeURIComponent(approvalId)}/decide`, {
        method: "POST",
        body: JSON.stringify(payload),
      });
    },

    listClarifications(pendingOnly = false): Promise<ClarificationRecord[]> {
      return http.request(`/api/clarifications?pending_only=${pendingOnly}`);
    },

    answerClarification(
      clarificationId: string,
      payload: { answer?: string; remember?: boolean; dismissed?: boolean }
    ): Promise<{
      clarification: ClarificationRecord;
      memory_key: string | null;
      resumed_run: RunRecord | null;
    }> {
      return http.request(
        `/api/clarifications/${encodeURIComponent(clarificationId)}/answer`,
        {
          method: "POST",
          body: JSON.stringify(payload),
        }
      );
    },

    // Phase 3 Standing Rules CRUD (gracefully returns [] on 404)
    listStandingRules(agentId?: string): Promise<StandingRuleRecord[]> {
      const qs = agentId ? `?agent_id=${encodeURIComponent(agentId)}` : "";
      return http.requestOptional<StandingRuleRecord[]>(`/api/rules${qs}`, []);
    },

    createStandingRule(payload: CreateStandingRuleRequest): Promise<StandingRuleRecord> {
      return http.request("/api/rules", {
        method: "POST",
        body: JSON.stringify(payload),
      });
    },

    updateStandingRule(
      ruleId: string,
      patch: UpdateStandingRuleRequest
    ): Promise<StandingRuleRecord> {
      return http.request(`/api/rules/${encodeURIComponent(ruleId)}`, {
        method: "PATCH",
        body: JSON.stringify(patch),
      });
    },

    revokeStandingRule(ruleId: string): Promise<{ deleted: boolean; id: string }> {
      return http.request(`/api/rules/${encodeURIComponent(ruleId)}`, {
        method: "DELETE",
      });
    },

    // Runs, Replay, Cancel, Audit
    listRuns(): Promise<RunRecord[]> {
      return http.request("/api/runs");
    },

    replayRun(runId: string, dryRun = true): Promise<RunRecord> {
      return http.request(`/api/runs/${encodeURIComponent(runId)}/replay`, {
        method: "POST",
        body: JSON.stringify({ dry_run: dryRun }),
      });
    },

    cancelRun(
      runId: string,
      reason?: string
    ): Promise<{
      run_id: string;
      status: string;
      canceled_run_ids: string[];
      canceled_task_ids: string[];
    }> {
      return http.request(`/api/runs/${encodeURIComponent(runId)}/cancel`, {
        method: "POST",
        body: JSON.stringify({ reason }),
      });
    },

    getRunAuditBundle(runId: string): Promise<RunAuditBundle> {
      return http.request(`/api/runs/${encodeURIComponent(runId)}/audit-bundle`);
    },

    listSubagents(threadId?: string, limit = 120): Promise<SubagentRunRecord[]> {
      const params = new URLSearchParams();
      if (threadId) params.set("thread_id", threadId);
      params.set("limit", String(limit));
      return http.request(`/api/subagents?${params.toString()}`);
    },

    listA2ATasks(correlationId?: string): Promise<A2ATaskRecord[]> {
      const qs = correlationId ? `?correlation_id=${encodeURIComponent(correlationId)}` : "";
      return http.request(`/api/a2a/tasks${qs}`);
    },

    listTraces(): Promise<CorrelationTrace[]> {
      return http.request("/api/traces");
    },

    cleanupOrphanedTraces(): Promise<{ deleted_events: number }> {
      return http.request("/api/traces/cleanup", { method: "POST" });
    },

    getMetrics(): Promise<EvaluatorMetrics> {
      return http.request("/api/metrics");
    },

    listEvents(): Promise<BusEvent[]> {
      return http.request("/api/events");
    },

    getEventRecipes(): Promise<EventRecipesResponse> {
      return http.request("/api/events/recipes");
    },

    sendTestEvent(payload: TestEventRequest): Promise<TestEventResponse> {
      return http.request("/api/events/test", {
        method: "POST",
        body: JSON.stringify(payload),
      });
    },

    getGlobalUsage(range: UsageRange = "7d"): Promise<GlobalUsageResponse> {
      return http.request(`/api/usage/summary?range=${encodeURIComponent(range)}`);
    },

    getAccountQuota(refresh = false): Promise<AccountQuotaResponse> {
      return http.request(`/api/usage/quota${refresh ? "?refresh=true" : ""}`);
    },
  };
}
