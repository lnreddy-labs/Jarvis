import type {
  RunRecord,
  TaskListSummary,
  TaskRecord,
  TodayBriefingResponse,
  UpdateTaskRequest,
} from "../types/jarvis";
import type { ApiTransport } from "./http";

export function createHomeApi(http: ApiTransport) {
  return {
    getTodayBriefing(): Promise<TodayBriefingResponse> {
      return http.request("/api/today");
    },

    generateTodayBriefing(): Promise<{ run: RunRecord; thread_id: string }> {
      return http.request("/api/today/briefing", {
        method: "POST",
        body: JSON.stringify({}),
      });
    },

    listTasks(params?: {
      status?: string;
      overdue_only?: boolean;
      no_due_date?: boolean;
      limit?: number;
    }): Promise<{ summary: TaskListSummary; tasks: TaskRecord[] }> {
      const qs = new URLSearchParams();
      if (params?.status) qs.set("status", params.status);
      if (params?.overdue_only !== undefined) qs.set("overdue_only", String(params.overdue_only));
      if (params?.no_due_date !== undefined) qs.set("no_due_date", String(params.no_due_date));
      if (params?.limit !== undefined) qs.set("limit", String(params.limit));
      const query = qs.toString();
      return http.request(`/api/tasks${query ? `?${query}` : ""}`);
    },

    createTask(payload: {
      title: string;
      notes?: string;
      priority?: "urgent" | "high" | "medium" | "low";
      due_at?: string;
      remind_at?: string;
      project?: string;
    }): Promise<{ created?: TaskRecord[]; tasks?: TaskRecord[] }> {
      return http.request("/api/tasks", {
        method: "POST",
        body: JSON.stringify(payload),
      });
    },

    updateTask(taskId: string, patch: UpdateTaskRequest): Promise<TaskRecord> {
      return http.request(`/api/tasks/${encodeURIComponent(taskId)}`, {
        method: "PATCH",
        body: JSON.stringify(patch),
      });
    },

    deleteTask(taskId: string): Promise<{ deleted: boolean; id: string }> {
      return http.request(`/api/tasks/${encodeURIComponent(taskId)}`, {
        method: "DELETE",
      });
    },
  };
}
