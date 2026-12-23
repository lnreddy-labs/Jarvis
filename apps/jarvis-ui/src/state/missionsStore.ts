import { jarvisClient } from "../api";
import { emitToast } from "../lib/toast";
import type {
  AutomationRecord,
  BudgetBreachInfo,
  CancelMissionRequest,
  CompleteMissionRequest,
  CreateMissionRequest,
  CreateMissionResponse,
  FailMissionRequest,
  MissionBudget,
  MissionDeliverable,
  MissionDetailResponse,
  MissionRecord,
  MissionStepRecord,
  MissionUsageSnapshot,
  ResumeMissionRequest,
  SwarmRecord,
} from "../types/jarvis";
import { createStore, useStore } from "./createStore";
import { homeActions } from "./homeStore";
import { navigationStore } from "./navigationStore";

export interface MissionsState {
  missions: MissionRecord[];
  missionDetailById: Record<string, MissionDetailResponse>;
  selectedMissionId: string | null;
  deliverables: MissionDeliverable[];
  swarms: SwarmRecord[];
  selectedSwarmId: string | null;
  swarmRevision: number;
  automations: AutomationRecord[];
  loadingMissions: boolean;
  loadingDetailId: string | null;
  loadingDeliverables: boolean;
}

const initialMissionFromLink = navigationStore.getState().initialDeepLink.missionId ?? null;

export const missionsStore = createStore<MissionsState>({
  missions: [],
  missionDetailById: {},
  selectedMissionId: initialMissionFromLink,
  deliverables: [],
  swarms: [],
  selectedSwarmId: initialMissionFromLink,
  swarmRevision: 0,
  automations: [],
  loadingMissions: false,
  loadingDetailId: null,
  loadingDeliverables: false,
});

export function isActiveMissionStatus(status: MissionRecord["status"]): boolean {
  return (
    status === "queued" ||
    status === "running" ||
    status === "waiting_approval" ||
    status === "waiting_input"
  );
}

export function isAttentionMissionStatus(status: MissionRecord["status"]): boolean {
  return (
    status === "waiting_approval" ||
    status === "waiting_input" ||
    status === "paused_budget" ||
    status === "interrupted"
  );
}

export function findSwarmForThread(
  swarms: SwarmRecord[],
  threadId?: string | null
): SwarmRecord | null {
  if (!threadId || swarms.length === 0) return null;
  const matches = swarms.filter(
    (s) =>
      s.coordinator_thread_id === threadId ||
      s.workers.some((w) => w.thread_id === threadId)
  );
  if (matches.length === 0) return null;
  matches.sort((a, b) => {
    const aActive = a.status.toLowerCase() === "active" ? 1 : 0;
    const bActive = b.status.toLowerCase() === "active" ? 1 : 0;
    if (aActive !== bActive) return bActive - aActive;
    return (Date.parse(b.updated_at || b.created_at) || 0) - (Date.parse(a.updated_at || a.created_at) || 0);
  });
  return matches[0] ?? null;
}

export function findMissionForThread(
  missions: MissionRecord[],
  swarms: SwarmRecord[],
  threadId?: string | null
): MissionRecord | null {
  if (!threadId || missions.length === 0) return null;
  const swarm = findSwarmForThread(swarms, threadId);
  const matches = missions.filter(
    (m) =>
      m.coordinator_thread_id === threadId ||
      (swarm && (m.swarm_id === swarm.id || swarm.mission_id === m.id))
  );
  if (matches.length === 0) return null;
  matches.sort((a, b) => {
    const aAct = isActiveMissionStatus(a.status) || isAttentionMissionStatus(a.status) ? 1 : 0;
    const bAct = isActiveMissionStatus(b.status) || isAttentionMissionStatus(b.status) ? 1 : 0;
    if (aAct !== bAct) return bAct - aAct;
    return (Date.parse(b.updated_at || b.created_at) || 0) - (Date.parse(a.updated_at || a.created_at) || 0);
  });
  return matches[0] ?? null;
}

export const missionsActions = {
  setSelectedMissionId(id: string | null) {
    missionsStore.setState({ selectedMissionId: id });
    if (id) {
      void missionsActions.loadMissionDetail(id);
    }
  },

  setSelectedSwarmId(id: string | null) {
    missionsStore.setState({ selectedSwarmId: id });
  },

  async refreshMissions() {
    missionsStore.setState({ loadingMissions: true });
    try {
      const list = await jarvisClient.listMissions({ limit: 100 });
      missionsStore.setState((prev) => ({
        ...prev,
        missions: list,
        loadingMissions: false,
        selectedMissionId:
          prev.selectedMissionId && list.some((m) => m.id === prev.selectedMissionId)
            ? prev.selectedMissionId
            : list[0]?.id ?? prev.selectedMissionId,
      }));
    } catch {
      missionsStore.setState({ loadingMissions: false });
    }
  },

  async loadMissionDetail(missionId: string): Promise<MissionDetailResponse | null> {
    missionsStore.setState({ loadingDetailId: missionId });
    try {
      const detail = await jarvisClient.getMission(missionId);
      if (detail) {
        missionsStore.setState((prev) => ({
          ...prev,
          loadingDetailId: prev.loadingDetailId === missionId ? null : prev.loadingDetailId,
          missionDetailById: {
            ...prev.missionDetailById,
            [missionId]: detail,
          },
          missions: prev.missions.some((m) => m.id === detail.mission.id)
            ? prev.missions.map((m) => (m.id === detail.mission.id ? detail.mission : m))
            : [detail.mission, ...prev.missions],
        }));
      } else {
        missionsStore.setState((prev) => ({
          ...prev,
          loadingDetailId: prev.loadingDetailId === missionId ? null : prev.loadingDetailId,
        }));
      }
      return detail;
    } catch {
      missionsStore.setState((prev) => ({
        ...prev,
        loadingDetailId: prev.loadingDetailId === missionId ? null : prev.loadingDetailId,
      }));
      return null;
    }
  },

  async refreshDeliverables(missionId?: string) {
    missionsStore.setState({ loadingDeliverables: true });
    try {
      const list = await jarvisClient.listDeliverables({
        mission_id: missionId,
        limit: 120,
      });
      missionsStore.setState({ deliverables: list, loadingDeliverables: false });
    } catch {
      missionsStore.setState({ loadingDeliverables: false });
    }
  },

  async refreshSwarms() {
    try {
      const list = await jarvisClient.listSwarms();
      missionsStore.setState({ swarms: list });
    } catch {
      // ignore
    }
  },

  async refreshAutomations() {
    try {
      const list = await jarvisClient.listAutomations();
      missionsStore.setState({ automations: list });
    } catch {
      // ignore
    }
  },

  async createMission(payload: CreateMissionRequest): Promise<CreateMissionResponse> {
    const res = await jarvisClient.createMission(payload, payload.idempotency_key ?? undefined);
    missionsActions.upsertMission(res.mission);
    missionsStore.setState({ selectedMissionId: res.mission.id });
    homeActions.bumpTodayRevision();
    void missionsActions.loadMissionDetail(res.mission.id);
    if (res.mission.mode === "swarm") {
      void missionsActions.refreshSwarms();
    }
    return res;
  },

  async resumeMission(missionId: string, payload?: ResumeMissionRequest): Promise<MissionRecord> {
    const updated = await jarvisClient.resumeMission(missionId, payload);
    missionsActions.upsertMission(updated);
    homeActions.bumpTodayRevision();
    void missionsActions.loadMissionDetail(missionId);
    return updated;
  },

  async cancelMission(missionId: string, payload?: CancelMissionRequest): Promise<MissionRecord> {
    const updated = await jarvisClient.cancelMission(missionId, payload);
    missionsActions.upsertMission(updated);
    homeActions.bumpTodayRevision();
    void missionsActions.loadMissionDetail(missionId);
    return updated;
  },

  async failMission(missionId: string, payload?: FailMissionRequest): Promise<MissionRecord> {
    const updated = await jarvisClient.failMission(missionId, payload);
    missionsActions.upsertMission(updated);
    homeActions.bumpTodayRevision();
    void missionsActions.loadMissionDetail(missionId);
    return updated;
  },

  async completeMission(
    missionId: string,
    payload?: CompleteMissionRequest
  ): Promise<MissionRecord> {
    const updated = await jarvisClient.completeMission(missionId, payload);
    missionsActions.upsertMission(updated);
    homeActions.bumpTodayRevision();
    void missionsActions.loadMissionDetail(missionId);
    return updated;
  },

  async updateMissionBudget(missionId: string, budget: MissionBudget): Promise<MissionRecord> {
    const updated = await jarvisClient.updateMissionBudget(missionId, budget);
    missionsActions.upsertMission(updated);
    void missionsActions.loadMissionDetail(missionId);
    return updated;
  },

  async deleteMission(missionId: string) {
    await jarvisClient.deleteMission(missionId);
    missionsStore.setState((prev) => {
      const nextList = prev.missions.filter((m) => m.id !== missionId);
      const nextDetails = { ...prev.missionDetailById };
      delete nextDetails[missionId];
      return {
        ...prev,
        missions: nextList,
        missionDetailById: nextDetails,
        selectedMissionId:
          prev.selectedMissionId === missionId ? nextList[0]?.id ?? null : prev.selectedMissionId,
      };
    });
    homeActions.bumpTodayRevision();
  },

  async saveDeliverableToWiki(deliverableId: string) {
    const res = await jarvisClient.saveDeliverableToWiki(deliverableId, { compile: true });
    if (res.deliverable) {
      missionsActions.upsertDeliverable(res.deliverable);
    }
    homeActions.bumpTodayRevision();
    return res;
  },

  async stopSwarm(swarmId: string) {
    try {
      await jarvisClient.stopSwarm(swarmId);
      emitToast({
        kind: "info",
        title: "Stopped swarm",
        detail: "All active workers canceled.",
      });
      await missionsActions.refreshSwarms();
      missionsStore.setState((prev) => ({ ...prev, swarmRevision: prev.swarmRevision + 1 }));
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Failed to stop swarm",
        detail: err instanceof Error ? err.message : undefined,
      });
    }
  },

  bumpSwarmRevision() {
    missionsStore.setState((prev) => ({ ...prev, swarmRevision: prev.swarmRevision + 1 }));
  },

  setSwarms(nextSwarms: SwarmRecord[]) {
    const nextIds = new Set(nextSwarms.map((s) => s.id));
    missionsStore.setState((prev) => ({
      ...prev,
      swarms: nextSwarms,
      selectedSwarmId:
        prev.selectedSwarmId && !nextIds.has(prev.selectedSwarmId)
          ? null
          : prev.selectedSwarmId,
    }));
  },

  upsertMission(mission: MissionRecord) {
    missionsStore.setState((prev) => {
      const exists = prev.missions.some((m) => m.id === mission.id);
      const nextMissions = exists
        ? prev.missions.map((m) => (m.id === mission.id ? mission : m))
        : [mission, ...prev.missions];
      const existingDetail = prev.missionDetailById[mission.id];
      return {
        ...prev,
        missions: nextMissions,
        missionDetailById: existingDetail
          ? {
              ...prev.missionDetailById,
              [mission.id]: { ...existingDetail, mission },
            }
          : prev.missionDetailById,
      };
    });
  },

  patchMissionUsage(
    missionId: string,
    usage: MissionUsageSnapshot,
    budget?: MissionBudget,
    breach?: BudgetBreachInfo | null
  ) {
    missionsStore.setState((prev) => {
      const patch = (m: MissionRecord): MissionRecord =>
        m.id !== missionId
          ? m
          : {
              ...m,
              usage,
              budget: budget ?? m.budget,
              budget_breach: breach !== undefined ? breach : m.budget_breach,
            };
      const existingDetail = prev.missionDetailById[missionId];
      return {
        ...prev,
        missions: prev.missions.map(patch),
        missionDetailById: existingDetail
          ? {
              ...prev.missionDetailById,
              [missionId]: {
                ...existingDetail,
                mission: patch(existingDetail.mission),
              },
            }
          : prev.missionDetailById,
      };
    });
  },

  upsertMissionStep(missionId: string, step: MissionStepRecord) {
    missionsStore.setState((prev) => {
      const detail = prev.missionDetailById[missionId];
      if (!detail) return prev;
      const exists = detail.steps.some((s) => s.id === step.id);
      const nextSteps = exists
        ? detail.steps.map((s) => (s.id === step.id ? step : s))
        : [...detail.steps, step].sort((a, b) => a.step_index - b.step_index);
      return {
        ...prev,
        missionDetailById: {
          ...prev.missionDetailById,
          [missionId]: { ...detail, steps: nextSteps },
        },
      };
    });
  },

  upsertDeliverable(deliverable: MissionDeliverable) {
    missionsStore.setState((prev) => {
      const existsGlobal = prev.deliverables.some((d) => d.id === deliverable.id);
      const nextGlobal = existsGlobal
        ? prev.deliverables.map((d) => (d.id === deliverable.id ? deliverable : d))
        : [deliverable, ...prev.deliverables];
      const detail = prev.missionDetailById[deliverable.mission_id];
      const nextDetailById = detail
        ? {
            ...prev.missionDetailById,
            [deliverable.mission_id]: {
              ...detail,
              deliverables: detail.deliverables.some((d) => d.id === deliverable.id)
                ? detail.deliverables.map((d) => (d.id === deliverable.id ? deliverable : d))
                : [deliverable, ...detail.deliverables],
            },
          }
        : prev.missionDetailById;
      const nextMissions = prev.missions.map((m) =>
        m.id === deliverable.mission_id && !existsGlobal
          ? { ...m, deliverable_count: m.deliverable_count + 1 }
          : m
      );
      return {
        ...prev,
        deliverables: nextGlobal,
        missionDetailById: nextDetailById,
        missions: nextMissions,
      };
    });
  },

  reconcileApproval(approvalId: string, status: string, missionId?: string | null) {
    const isPending = status === "pending";
    const affectedMissionIds = new Set<string>();
    if (missionId) affectedMissionIds.add(missionId);

    missionsStore.setState((prev) => {
      let changed = false;
      const nextDetailById: Record<string, MissionDetailResponse> = { ...prev.missionDetailById };

      for (const [mid, detail] of Object.entries(prev.missionDetailById)) {
        const hadApproval = detail.pending_approvals.some((a) => a.id === approvalId);
        if (hadApproval && !isPending) {
          affectedMissionIds.add(mid);
          changed = true;
          const nextPending = detail.pending_approvals.filter((a) => a.id !== approvalId);
          nextDetailById[mid] = {
            ...detail,
            pending_approvals: nextPending,
            mission: {
              ...detail.mission,
              pending_approval_count: nextPending.length,
              status:
                nextPending.length === 0 && detail.mission.status === "waiting_approval"
                  ? "running"
                  : detail.mission.status,
            },
          };
        }
      }

      const nextMissions = prev.missions.map((m) => {
        if (!affectedMissionIds.has(m.id)) return m;
        if (!isPending && m.pending_approval_count > 0) {
          changed = true;
          const nextCount = Math.max(0, m.pending_approval_count - 1);
          return {
            ...m,
            pending_approval_count: nextCount,
            status: nextCount === 0 && m.status === "waiting_approval" ? "running" : m.status,
          };
        }
        return m;
      });

      return changed
        ? { ...prev, missions: nextMissions, missionDetailById: nextDetailById }
        : prev;
    });

    if (affectedMissionIds.size > 0 || !isPending) {
      void missionsActions.refreshMissions();
      for (const mid of affectedMissionIds) {
        void missionsActions.loadMissionDetail(mid);
      }
    }
  },

  reconcileClarification(clarificationId: string, status: string, missionId?: string | null) {
    const isPending = status === "pending";
    const affectedMissionIds = new Set<string>();
    if (missionId) affectedMissionIds.add(missionId);

    missionsStore.setState((prev) => {
      let changed = false;
      const nextDetailById: Record<string, MissionDetailResponse> = { ...prev.missionDetailById };

      for (const [mid, detail] of Object.entries(prev.missionDetailById)) {
        const hadClarification = detail.pending_clarifications.some((c) => c.id === clarificationId);
        if (hadClarification && !isPending) {
          affectedMissionIds.add(mid);
          changed = true;
          const nextPending = detail.pending_clarifications.filter((c) => c.id !== clarificationId);
          nextDetailById[mid] = {
            ...detail,
            pending_clarifications: nextPending,
            mission: {
              ...detail.mission,
              pending_clarification_count: nextPending.length,
              status:
                nextPending.length === 0 && detail.mission.status === "waiting_input"
                  ? "running"
                  : detail.mission.status,
            },
          };
        }
      }

      const nextMissions = prev.missions.map((m) => {
        if (!affectedMissionIds.has(m.id)) return m;
        if (!isPending && m.pending_clarification_count > 0) {
          changed = true;
          const nextCount = Math.max(0, m.pending_clarification_count - 1);
          return {
            ...m,
            pending_clarification_count: nextCount,
            status: nextCount === 0 && m.status === "waiting_input" ? "running" : m.status,
          };
        }
        return m;
      });

      return changed
        ? { ...prev, missions: nextMissions, missionDetailById: nextDetailById }
        : prev;
    });

    if (affectedMissionIds.size > 0 || !isPending) {
      void missionsActions.refreshMissions();
      for (const mid of affectedMissionIds) {
        void missionsActions.loadMissionDetail(mid);
      }
    }
  },
};

export function useMissionsStore<S = MissionsState>(
  selector?: (state: MissionsState) => S
): S {
  return useStore(missionsStore, selector);
}
