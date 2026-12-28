import type {
  AddSwarmWorkerRequest,
  AutomationRecord,
  BusEvent,
  CancelMissionRequest,
  CompleteMissionRequest,
  CreateMissionRequest,
  CreateMissionResponse,
  CreateSwarmRequest,
  FailMissionRequest,
  MergeSwarmWorktreeRequest,
  MergeSwarmWorktreeResponse,
  MissionBudget,
  MissionDeliverable,
  MissionDetailResponse,
  MissionRecord,
  PostSwarmMessageRequest,
  PromoteThreadToMissionRequest,
  ResumeMissionRequest,
  SwarmDetailResponse,
  SwarmMessageRecord,
  SwarmRecord,
  SwarmWorkerRecord,
  SwarmWorktreeDiffResponse,
  UpdateMissionRequest,
  UpdateSwarmStatusRequest,
  UpdateSwarmWorkerModelRequest,
  UpsertAutomationRequest,
  WikiPageDetail,
} from "../types/jarvis";
import type { ApiTransport } from "./http";

export function createMissionsApi(http: ApiTransport) {
  return {
    // -----------------------------------------------------------------------
    // Phase 2 Missions & Deliverables (gracefully tolerant of older daemons)
    // -----------------------------------------------------------------------
    listMissions(params?: {
      status?: string;
      mode?: string;
      limit?: number;
    }): Promise<MissionRecord[]> {
      const qs = new URLSearchParams();
      if (params?.status) qs.set("status", params.status);
      if (params?.mode) qs.set("mode", params.mode);
      if (params?.limit !== undefined) qs.set("limit", String(params.limit));
      const query = qs.toString();
      return http.requestOptional<MissionRecord[]>(
        `/api/missions${query ? `?${query}` : ""}`,
        []
      );
    },

    getMission(missionId: string): Promise<MissionDetailResponse | null> {
      return http.requestOptional<MissionDetailResponse | null>(
        `/api/missions/${encodeURIComponent(missionId)}`,
        null
      );
    },

    createMission(
      payload: CreateMissionRequest,
      idempotencyKey?: string
    ): Promise<CreateMissionResponse> {
      const headers: Record<string, string> = {};
      if (idempotencyKey) headers["Idempotency-Key"] = idempotencyKey;
      return http.request<CreateMissionResponse>("/api/missions", {
        method: "POST",
        headers,
        body: JSON.stringify(payload),
      });
    },

    async promoteThreadToMission(
      threadId: string,
      payload: PromoteThreadToMissionRequest
    ): Promise<CreateMissionResponse> {
      const res = await http.request<CreateMissionResponse | MissionRecord>(
        `/api/threads/${encodeURIComponent(threadId)}/promote-mission`,
        {
          method: "POST",
          body: JSON.stringify(payload),
        }
      );
      if ("mission" in res && res.mission) {
        return res;
      }
      return { mission: res as MissionRecord, deduplicated: false };
    },

    updateMission(
      missionId: string,
      patch: UpdateMissionRequest
    ): Promise<MissionRecord> {
      return http.request(`/api/missions/${encodeURIComponent(missionId)}`, {
        method: "PATCH",
        body: JSON.stringify(patch),
      });
    },

    updateMissionBudget(
      missionId: string,
      budget: MissionBudget
    ): Promise<MissionRecord> {
      return http.request(`/api/missions/${encodeURIComponent(missionId)}/budget`, {
        method: "PATCH",
        body: JSON.stringify(budget),
      });
    },

    resumeMission(
      missionId: string,
      payload?: ResumeMissionRequest
    ): Promise<MissionRecord> {
      return http.request(`/api/missions/${encodeURIComponent(missionId)}/resume`, {
        method: "POST",
        body: JSON.stringify(payload ?? {}),
      });
    },

    cancelMission(
      missionId: string,
      payload?: CancelMissionRequest
    ): Promise<MissionRecord> {
      return http.request(`/api/missions/${encodeURIComponent(missionId)}/cancel`, {
        method: "POST",
        body: JSON.stringify(payload ?? {}),
      });
    },

    failMission(
      missionId: string,
      payload?: FailMissionRequest
    ): Promise<MissionRecord> {
      const body = {
        reason: payload?.reason ?? payload?.error ?? "Marked failed by user",
      };
      return http.request(`/api/missions/${encodeURIComponent(missionId)}/fail`, {
        method: "POST",
        body: JSON.stringify(body),
      });
    },

    completeMission(
      missionId: string,
      payload?: CompleteMissionRequest
    ): Promise<MissionRecord> {
      return http.request(`/api/missions/${encodeURIComponent(missionId)}/complete`, {
        method: "POST",
        body: JSON.stringify(payload ?? { accept_partial: true }),
      });
    },

    deleteMission(missionId: string): Promise<{ deleted: boolean; id?: string }> {
      return http.request(`/api/missions/${encodeURIComponent(missionId)}`, {
        method: "DELETE",
      });
    },

    listDeliverables(params?: {
      mission_id?: string;
      limit?: number;
    }): Promise<MissionDeliverable[]> {
      const qs = new URLSearchParams();
      if (params?.mission_id) qs.set("mission_id", params.mission_id);
      if (params?.limit !== undefined) qs.set("limit", String(params.limit));
      const query = qs.toString();
      return http.requestOptional<MissionDeliverable[]>(
        `/api/deliverables${query ? `?${query}` : ""}`,
        []
      );
    },

    saveDeliverableToWiki(
      deliverableId: string,
      payload?: { category?: string; title?: string; compile?: boolean }
    ): Promise<{ saved_path?: string; page?: WikiPageDetail; deliverable?: MissionDeliverable }> {
      return http.request(
        `/api/deliverables/${encodeURIComponent(deliverableId)}/save-to-wiki`,
        {
          method: "POST",
          body: JSON.stringify(payload ?? {}),
        }
      );
    },

    // -----------------------------------------------------------------------
    // Automations / Schedules
    // -----------------------------------------------------------------------
    listAutomations(): Promise<AutomationRecord[]> {
      return http.request("/api/automations");
    },

    createAutomation(payload: UpsertAutomationRequest): Promise<AutomationRecord> {
      return http.request("/api/automations", {
        method: "POST",
        body: JSON.stringify(payload),
      });
    },

    updateAutomation(
      automationId: string,
      payload: UpsertAutomationRequest
    ): Promise<AutomationRecord> {
      return http.request(`/api/automations/${encodeURIComponent(automationId)}`, {
        method: "PUT",
        body: JSON.stringify(payload),
      });
    },

    toggleAutomation(automationId: string, enabled: boolean): Promise<AutomationRecord> {
      return http.request(`/api/automations/${encodeURIComponent(automationId)}/toggle`, {
        method: "PATCH",
        body: JSON.stringify({ enabled }),
      });
    },

    archiveAutomation(agentId: string, archived: boolean): Promise<AutomationRecord> {
      return http.request(`/api/automations/${encodeURIComponent(agentId)}/archive`, {
        method: "POST",
        body: JSON.stringify({ archived }),
      });
    },

    deleteAutomation(automationId: string): Promise<{ deleted: boolean; id: string }> {
      return http.request(`/api/automations/${encodeURIComponent(automationId)}`, {
        method: "DELETE",
      });
    },

    listAutomationEvents(agentId: string): Promise<{ events: BusEvent[] }> {
      return http.request(`/api/automations/${encodeURIComponent(agentId)}/events`);
    },

    // -----------------------------------------------------------------------
    // Swarms
    // -----------------------------------------------------------------------
    listSwarms(): Promise<SwarmRecord[]> {
      return http.request("/api/swarms");
    },

    getSwarm(
      swarmId: string,
      opts?: { beforeSeq?: number; limit?: number }
    ): Promise<SwarmDetailResponse> {
      const params = new URLSearchParams();
      if (opts?.beforeSeq != null) params.set("before_seq", String(opts.beforeSeq));
      if (opts?.limit != null) params.set("limit", String(opts.limit));
      const qs = params.toString();
      return http.request(`/api/swarms/${encodeURIComponent(swarmId)}${qs ? `?${qs}` : ""}`);
    },

    createSwarm(payload: CreateSwarmRequest): Promise<SwarmDetailResponse> {
      return http.request("/api/swarms", {
        method: "POST",
        body: JSON.stringify(payload),
      });
    },

    addSwarmWorker(
      swarmId: string,
      payload: AddSwarmWorkerRequest
    ): Promise<SwarmWorkerRecord> {
      return http.request(`/api/swarms/${encodeURIComponent(swarmId)}/workers`, {
        method: "POST",
        body: JSON.stringify(payload),
      });
    },

    postSwarmMessage(
      swarmId: string,
      payload: PostSwarmMessageRequest
    ): Promise<SwarmMessageRecord> {
      return http.request(`/api/swarms/${encodeURIComponent(swarmId)}/messages`, {
        method: "POST",
        body: JSON.stringify(payload),
      });
    },

    stopSwarm(
      swarmId: string,
      payload?: { reason?: string; status?: string }
    ): Promise<SwarmRecord> {
      return http.request(`/api/swarms/${encodeURIComponent(swarmId)}/stop`, {
        method: "POST",
        body: JSON.stringify(payload ?? {}),
      });
    },

    stopSwarmWorker(swarmId: string, workerId: string): Promise<SwarmWorkerRecord> {
      return http.request(
        `/api/swarms/${encodeURIComponent(swarmId)}/workers/${encodeURIComponent(workerId)}/stop`,
        { method: "POST" }
      );
    },

    retrySwarmWorker(
      swarmId: string,
      workerId: string,
      instruction?: string
    ): Promise<SwarmWorkerRecord> {
      return http.request(
        `/api/swarms/${encodeURIComponent(swarmId)}/workers/${encodeURIComponent(workerId)}/retry`,
        {
          method: "POST",
          body: JSON.stringify({ instruction }),
        }
      );
    },

    getSwarmWorkerDiff(
      swarmId: string,
      workerId: string
    ): Promise<SwarmWorktreeDiffResponse> {
      return http.request(
        `/api/swarms/${encodeURIComponent(swarmId)}/workers/${encodeURIComponent(workerId)}/diff`
      );
    },

    mergeSwarmWorkerWorktree(
      swarmId: string,
      workerId: string,
      payload?: MergeSwarmWorktreeRequest
    ): Promise<MergeSwarmWorktreeResponse> {
      return http.request(
        `/api/swarms/${encodeURIComponent(swarmId)}/workers/${encodeURIComponent(workerId)}/merge`,
        {
          method: "POST",
          body: JSON.stringify(payload ?? {}),
        }
      );
    },

    updateSwarmWorkerModel(
      swarmId: string,
      workerId: string,
      payload: UpdateSwarmWorkerModelRequest
    ): Promise<SwarmWorkerRecord> {
      return http.request(
        `/api/swarms/${encodeURIComponent(swarmId)}/workers/${encodeURIComponent(workerId)}/model`,
        {
          method: "PATCH",
          body: JSON.stringify(payload),
        }
      );
    },

    updateSwarmStatus(
      swarmId: string,
      status: UpdateSwarmStatusRequest["status"]
    ): Promise<SwarmRecord> {
      const body: UpdateSwarmStatusRequest = { status };
      return http.request(`/api/swarms/${encodeURIComponent(swarmId)}`, {
        method: "PATCH",
        body: JSON.stringify(body),
      });
    },

    deleteSwarm(swarmId: string): Promise<{ deleted: boolean; id?: string }> {
      return http.request(`/api/swarms/${encodeURIComponent(swarmId)}`, {
        method: "DELETE",
      });
    },

    removeSwarmWorker(
      swarmId: string,
      workerId: string,
      opts?: { force?: boolean }
    ): Promise<{ removed?: boolean; deleted?: boolean; worker_id?: string }> {
      const qs = opts?.force ? "?force=true" : "";
      return http.request(
        `/api/swarms/${encodeURIComponent(swarmId)}/workers/${encodeURIComponent(workerId)}${qs}`,
        { method: "DELETE" }
      );
    },
  };
}
