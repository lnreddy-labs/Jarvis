import type {
  ContinuityEntitiesQueryParams,
  ContinuityEntity,
  ContinuityInjectionRecord,
  ContinuityMaintenanceRequest,
  ContinuityMemoriesQueryParams,
  ContinuityMemory,
  ContinuityOpenLoopsQueryParams,
  ContinuityPreviewRequest,
  ContinuityPreviewResponse,
  ContinuityStateBrief,
  ContinuityStateQueryParams,
  MaintenanceReport,
  UpdateContinuityMemoryRequest,
  UpsertContinuityMemory,
} from "../types/continuity";
import { ApiTransport } from "./http";

function buildQuery(entries: Record<string, string | number | boolean | undefined | null>): string {
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(entries)) {
    if (value === undefined || value === null || value === "") continue;
    params.set(key, String(value));
  }
  const qs = params.toString();
  return qs ? `?${qs}` : "";
}

export function createContinuityApi(http: ApiTransport) {
  return {
    getContinuityState(params?: ContinuityStateQueryParams): Promise<ContinuityStateBrief> {
      const qs = buildQuery({
        zone: params?.zone,
        scope: params?.scope,
      });
      return http.request(`/api/continuity/state${qs}`);
    },

    listContinuityMemories(
      params?: ContinuityMemoriesQueryParams
    ): Promise<{ memories: ContinuityMemory[] }> {
      const qs = buildQuery({
        category: params?.category,
        zone: params?.zone,
        scope: params?.scope,
        status: params?.status,
        q: params?.q,
        limit: params?.limit,
      });
      return http.request(`/api/continuity/memories${qs}`);
    },

    createContinuityMemory(payload: UpsertContinuityMemory): Promise<ContinuityMemory> {
      return http.request("/api/continuity/memories", {
        method: "POST",
        body: JSON.stringify({
          ...payload,
          tags: payload.tags ?? [],
        }),
      });
    },

    updateContinuityMemory(
      id: string,
      payload: UpdateContinuityMemoryRequest
    ): Promise<ContinuityMemory> {
      return http.request(`/api/continuity/memories/${encodeURIComponent(id)}`, {
        method: "PATCH",
        body: JSON.stringify(payload),
      });
    },

    deleteContinuityMemory(id: string): Promise<{ deleted: boolean; id: string }> {
      return http.request(`/api/continuity/memories/${encodeURIComponent(id)}`, {
        method: "DELETE",
      });
    },

    listContinuityOpenLoops(
      params?: ContinuityOpenLoopsQueryParams
    ): Promise<{ open_loops: ContinuityMemory[] }> {
      const qs = buildQuery({
        zone: params?.zone,
        include_resolved: params?.include_resolved,
      });
      return http.request(`/api/continuity/open-loops${qs}`);
    },

    resolveContinuityOpenLoop(
      id: string,
      resolutionNote?: string
    ): Promise<ContinuityMemory> {
      const body =
        resolutionNote && resolutionNote.trim()
          ? { resolution_note: resolutionNote.trim() }
          : {};
      return http.request(`/api/continuity/open-loops/${encodeURIComponent(id)}/resolve`, {
        method: "POST",
        body: JSON.stringify(body),
      });
    },

    listContinuityEntities(
      params?: ContinuityEntitiesQueryParams
    ): Promise<{ entities: ContinuityEntity[] }> {
      const qs = buildQuery({
        zone: params?.zone,
        kind: params?.kind,
        limit: params?.limit,
      });
      return http.request(`/api/continuity/entities${qs}`);
    },

    previewContinuityResolve(
      payload: ContinuityPreviewRequest
    ): Promise<ContinuityPreviewResponse> {
      return http.request("/api/continuity/resolve-preview", {
        method: "POST",
        body: JSON.stringify(payload),
      });
    },

    getContinuityRunProvenance(
      runId: string
    ): Promise<{ injections: ContinuityInjectionRecord[] }> {
      return http.request(`/api/continuity/runs/${encodeURIComponent(runId)}/provenance`);
    },

    runContinuityMaintenance(
      payload: ContinuityMaintenanceRequest = { sync_wiki: true }
    ): Promise<MaintenanceReport> {
      return http.request("/api/continuity/maintenance", {
        method: "POST",
        body: JSON.stringify(payload),
      });
    },
  };
}

export type ContinuityApi = ReturnType<typeof createContinuityApi>;

export const continuityApi = createContinuityApi(new ApiTransport());
