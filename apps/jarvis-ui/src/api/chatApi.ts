import type {
  AttachmentRecord,
  MessageRecord,
  RunRecord,
  ThreadRecord,
  ThreadUsageResponse,
  ThreadWorkspacePatch,
} from "../types/jarvis";
import type { ApiTransport } from "./http";

export function createChatApi(http: ApiTransport) {
  return {
    listThreads(): Promise<ThreadRecord[]> {
      return http.request("/api/threads");
    },

    ensureMainStreamThread(): Promise<ThreadRecord> {
      return http.request("/api/threads/main", {
        method: "POST",
      });
    },

    createThread(
      agentId: string,
      options?: string | ThreadWorkspacePatch
    ): Promise<ThreadRecord> {
      const payload =
        typeof options === "string"
          ? { agent_id: agentId, title: options }
          : { agent_id: agentId, ...(options ?? {}) };
      return http.request("/api/threads", {
        method: "POST",
        body: JSON.stringify(payload),
      });
    },

    updateThread(threadId: string, patch: ThreadWorkspacePatch): Promise<ThreadRecord> {
      return http.request(`/api/threads/${encodeURIComponent(threadId)}`, {
        method: "PATCH",
        body: JSON.stringify(patch),
      });
    },

    deleteThread(threadId: string): Promise<{ deleted: boolean; id: string }> {
      return http.request(`/api/threads/${encodeURIComponent(threadId)}`, {
        method: "DELETE",
      });
    },

    listMessages(threadId: string): Promise<MessageRecord[]> {
      return http.request(`/api/threads/${encodeURIComponent(threadId)}/messages`);
    },

    getThreadUsage(threadId: string): Promise<ThreadUsageResponse> {
      return http.request(`/api/threads/${encodeURIComponent(threadId)}/usage`);
    },

    postMessage(
      threadId: string,
      content: string,
      dryRun = false,
      attachments?: AttachmentRecord[],
      targetAgentId?: string | null
    ): Promise<RunRecord> {
      const trimmedTarget = targetAgentId?.trim() || undefined;
      return http.request(`/api/threads/${encodeURIComponent(threadId)}/messages`, {
        method: "POST",
        body: JSON.stringify({
          content,
          dry_run: dryRun,
          attachments,
          ...(trimmedTarget ? { target_agent_id: trimmedTarget } : {}),
        }),
      });
    },

    cancelThreadRuns(
      threadId: string,
      reason?: string
    ): Promise<{
      thread_id: string;
      status: string;
      canceled_run_ids: string[];
      canceled_task_ids: string[];
    }> {
      return http.request(`/api/threads/${encodeURIComponent(threadId)}/cancel`, {
        method: "POST",
        body: JSON.stringify({ reason }),
      });
    },
  };
}
