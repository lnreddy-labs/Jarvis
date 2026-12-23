import { jarvisClient, type ApprovalDecisionPayload } from "../api";
import type {
  A2ATaskRecord,
  ApprovalRecord,
  AutonomyDecisionAuditRecord,
  BusEvent,
  ClarificationRecord,
  CorrelationTrace,
  CreateStandingRuleRequest,
  EvaluatorMetrics,
  RunRecord,
  StandingRuleRecord,
  SubagentRunRecord,
  UpdateStandingRuleRequest,
} from "../types/jarvis";
import { createStore, useStore } from "./createStore";
import { homeActions } from "./homeStore";
import { missionsActions } from "./missionsStore";

export const ACTIVE_RUN_STATUSES = new Set<RunRecord["status"]>([
  "running",
  "waiting_approval",
  "waiting_input",
  "waiting_auth",
]);

export function isActiveRunStatus(status: RunRecord["status"]): boolean {
  return ACTIVE_RUN_STATUSES.has(status);
}

export interface ActivityState {
  approvals: ApprovalRecord[];
  clarifications: ClarificationRecord[];
  rules: StandingRuleRecord[];
  runs: RunRecord[];
  subagents: SubagentRunRecord[];
  subagentStreamingById: Record<string, string>;
  subagentReasoningById: Record<string, string>;
  selectedSubagentId: string | null;
  a2aTasks: A2ATaskRecord[];
  traces: CorrelationTrace[];
  events: BusEvent[];
  metrics: EvaluatorMetrics | null;
  replayingRunId: string | null;
  policyAuditEvents: AutonomyDecisionAuditRecord[];
}

export const activityStore = createStore<ActivityState>({
  approvals: [],
  clarifications: [],
  rules: [],
  runs: [],
  subagents: [],
  subagentStreamingById: {},
  subagentReasoningById: {},
  selectedSubagentId: null,
  a2aTasks: [],
  traces: [],
  events: [],
  metrics: null,
  replayingRunId: null,
  policyAuditEvents: [],
});

export const activityActions = {
  async refreshApprovals() {
    try {
      const list = await jarvisClient.listApprovals(false);
      activityStore.setState({ approvals: list });
    } catch {
      // ignore
    }
  },

  async refreshClarifications() {
    try {
      const list = await jarvisClient.listClarifications(false);
      activityStore.setState({ clarifications: list });
    } catch {
      // ignore
    }
  },

  async refreshRules() {
    try {
      const list = await jarvisClient.listStandingRules();
      activityStore.setState({ rules: list });
    } catch {
      // ignore
    }
  },

  async createRule(payload: CreateStandingRuleRequest): Promise<StandingRuleRecord> {
    const created = await jarvisClient.createStandingRule(payload);
    activityStore.setState((prev) => ({
      ...prev,
      rules: [created, ...prev.rules.filter((r) => r.id !== created.id)],
    }));
    return created;
  },

  async updateRule(
    ruleId: string,
    patch: UpdateStandingRuleRequest
  ): Promise<StandingRuleRecord> {
    const updated = await jarvisClient.updateStandingRule(ruleId, patch);
    activityStore.setState((prev) => ({
      ...prev,
      rules: prev.rules.map((r) => (r.id === ruleId ? updated : r)),
    }));
    return updated;
  },

  async revokeRule(ruleId: string) {
    await jarvisClient.revokeStandingRule(ruleId);
    activityStore.setState((prev) => ({
      ...prev,
      rules: prev.rules.filter((r) => r.id !== ruleId),
    }));
  },

  async refreshRuns() {
    try {
      const list = await jarvisClient.listRuns();
      activityStore.setState({ runs: list });
    } catch {
      // ignore
    }
  },

  async refreshSubagents() {
    try {
      const list = await jarvisClient.listSubagents();
      activityStore.setState({ subagents: list });
    } catch {
      // ignore
    }
  },

  async refreshA2ATasks() {
    try {
      const list = await jarvisClient.listA2ATasks();
      activityStore.setState({ a2aTasks: list });
    } catch {
      // ignore
    }
  },

  async refreshTraces() {
    try {
      const list = await jarvisClient.listTraces();
      activityStore.setState({ traces: list });
    } catch {
      // ignore
    }
  },

  async refreshEvents() {
    try {
      const list = await jarvisClient.listEvents();
      activityStore.setState({ events: list });
    } catch {
      // ignore
    }
  },

  async refreshMetrics() {
    try {
      const data = await jarvisClient.getMetrics();
      activityStore.setState({ metrics: data });
    } catch {
      // ignore
    }
  },

  setSelectedSubagentId(id: string | null) {
    activityStore.setState({ selectedSubagentId: id });
  },

  async decideApproval(approvalId: string, payload: ApprovalDecisionPayload) {
    const updated = await jarvisClient.decideApproval(approvalId, payload);
    activityStore.setState((prev) => ({
      ...prev,
      approvals: [updated, ...prev.approvals.filter((a) => a.id !== updated.id)],
    }));
    missionsActions.reconcileApproval(updated.id, updated.status, updated.mission_id);
    homeActions.bumpTodayRevision();
    void activityActions.refreshApprovals();
    void activityActions.refreshRuns();
    void activityActions.refreshRules();
  },

  async answerClarification(
    clarificationId: string,
    payload: { answer?: string; remember?: boolean; dismissed?: boolean }
  ) {
    const resp = await jarvisClient.answerClarification(clarificationId, payload);
    activityStore.setState((prev) => ({
      ...prev,
      clarifications: prev.clarifications.map((c) =>
        c.id === clarificationId ? resp.clarification : c
      ),
      runs: resp.resumed_run
        ? [resp.resumed_run, ...prev.runs.filter((r) => r.id !== resp.resumed_run!.id)]
        : prev.runs,
    }));
    missionsActions.reconcileClarification(
      resp.clarification.id,
      resp.clarification.status,
      resp.clarification.mission_id
    );
    homeActions.bumpTodayRevision();
    void activityActions.refreshClarifications();
    void activityActions.refreshRuns();
    return resp;
  },

  async replayRun(runId: string): Promise<RunRecord> {
    activityStore.setState({ replayingRunId: runId });
    try {
      const replayed = await jarvisClient.replayRun(runId, true);
      activityStore.setState((prev) => ({
        ...prev,
        runs: [replayed, ...prev.runs.filter((r) => r.id !== replayed.id)],
      }));
      void activityActions.refreshTraces();
      return replayed;
    } finally {
      activityStore.setState({ replayingRunId: null });
    }
  },

  upsertRun(run: RunRecord) {
    activityStore.setState((prev) => ({
      ...prev,
      runs: [run, ...prev.runs.filter((r) => r.id !== run.id)],
    }));
  },

  pushEvent(evt: BusEvent) {
    activityStore.setState((prev) => ({
      ...prev,
      events: [evt, ...prev.events].slice(0, 120),
    }));
  },

  pushPolicyAudit(record: AutonomyDecisionAuditRecord) {
    activityStore.setState((prev) => ({
      ...prev,
      policyAuditEvents: [record, ...prev.policyAuditEvents].slice(0, 100),
    }));
  },
};

export function useActivityStore<S = ActivityState>(
  selector?: (state: ActivityState) => S
): S {
  return useStore(activityStore, selector);
}
