import type {
  BrowserStatus,
  BrowserTabInfo,
  BusEvent,
  WorkspaceDiffResponse,
  WorkspaceFileResponse,
  WorkspaceTreeResponse,
} from "../types/jarvis";
import type { ApiTransport } from "./http";

export function createWorkspaceApi(http: ApiTransport) {
  return {
    pickWorkspaceFolder(
      initialDir?: string | null,
      title?: string
    ): Promise<{ path: string | null; canceled: boolean }> {
      return http.request("/api/workspace/pick-folder", {
        method: "POST",
        body: JSON.stringify({
          initial_dir: initialDir || undefined,
          title: title || undefined,
        }),
      });
    },

    getWorkspaceTree(
      root?: string | null,
      path?: string,
      showHidden = false
    ): Promise<WorkspaceTreeResponse> {
      const params = new URLSearchParams();
      if (root) params.set("root", root);
      if (path) params.set("path", path);
      if (showHidden) params.set("show_hidden", "true");
      return http.request(`/api/workspace/tree?${params.toString()}`);
    },

    getWorkspaceFile(
      root: string | null | undefined,
      path: string
    ): Promise<WorkspaceFileResponse> {
      const params = new URLSearchParams();
      if (root) params.set("root", root);
      params.set("path", path);
      return http.request(`/api/workspace/file?${params.toString()}`);
    },

    getWorkspaceDiff(
      root: string | null | undefined,
      path: string
    ): Promise<WorkspaceDiffResponse> {
      const params = new URLSearchParams();
      if (root) params.set("root", root);
      params.set("path", path);
      return http.request(`/api/workspace/diff?${params.toString()}`);
    },

    getBrowserStatus(): Promise<BrowserStatus> {
      return http.request("/api/browser/status");
    },

    startSharedBrowser(): Promise<BrowserStatus> {
      return http.request("/api/browser/start", { method: "POST" });
    },

    stopSharedBrowser(): Promise<BrowserStatus> {
      return http.request("/api/browser/stop", { method: "POST" });
    },

    newBrowserTab(
      url?: string,
      opts?: { thread_id?: string; label?: string; isolated?: boolean }
    ): Promise<BrowserTabInfo> {
      const body: Record<string, unknown> = {
        url,
        thread_id: opts?.thread_id,
        label: opts?.label,
      };
      if (opts?.isolated !== undefined) {
        body.isolated = opts.isolated;
      }
      return http.request("/api/browser/tabs", {
        method: "POST",
        body: JSON.stringify(body),
      });
    },

    setBrowserThreadIsolation(
      threadId: string,
      isolated: boolean
    ): Promise<{ ok: boolean; thread_id: string; isolated: boolean; status: BrowserStatus }> {
      return http.request("/api/browser/isolation", {
        method: "POST",
        body: JSON.stringify({ thread_id: threadId, isolated }),
      });
    },

    activateBrowserTab(id: string): Promise<BrowserStatus> {
      return http.request(`/api/browser/tabs/${encodeURIComponent(id)}/activate`, {
        method: "POST",
      });
    },

    closeBrowserTab(id: string): Promise<BrowserStatus> {
      return http.request(`/api/browser/tabs/${encodeURIComponent(id)}`, {
        method: "DELETE",
      });
    },

    browserTakeover(payload?: {
      reason?: string;
      url?: string;
      thread_id?: string;
      agent_id?: string;
      tab_id?: string;
    }): Promise<BrowserStatus> {
      return http.request("/api/browser/takeover", {
        method: "POST",
        body: JSON.stringify(payload ?? {}),
      });
    },

    browserHandback(payload?: {
      note?: string;
      thread_id?: string;
      tab_id?: string;
    }): Promise<BrowserStatus> {
      return http.request("/api/browser/handback", {
        method: "POST",
        body: JSON.stringify(payload ?? {}),
      });
    },

    browserPopout(headed: boolean): Promise<BrowserStatus> {
      return http.request("/api/browser/popout", {
        method: "POST",
        body: JSON.stringify({ headed }),
      });
    },

    setBrowserTabOwner(
      id: string,
      payload: {
        agent_id?: string | null;
        label?: string | null;
        mission_id?: string | null;
        thread_id?: string | null;
        is_agent_tab?: boolean;
      }
    ): Promise<BrowserStatus> {
      return http.request(`/api/browser/tabs/${encodeURIComponent(id)}/owner`, {
        method: "POST",
        body: JSON.stringify(payload),
      });
    },

    getBrowserWebSocketUrl(targetId: string): string {
      const url =
        http.baseUrl.replace(/^http/, "ws") + `/ws/browser/${encodeURIComponent(targetId)}`;
      return http.appendWsToken(url);
    },

    connectEventStream(
      onEvent: (event: BusEvent) => void,
      onStateChange?: (connected: boolean) => void
    ): () => void {
      const BASE_BACKOFF_MS = 500;
      const MAX_BACKOFF_MS = 15_000;
      let closed = false;
      let ws: WebSocket | null = null;
      let retryTimer: number | undefined;
      let lastSeq = 0;
      let lastBaseWsUrl = "";
      let reconnectAttempt = 0;

      const nextReconnectDelayMs = (): number => {
        const expDelay = Math.min(MAX_BACKOFF_MS, BASE_BACKOFF_MS * 2 ** reconnectAttempt);
        reconnectAttempt = Math.min(reconnectAttempt + 1, 10);
        const jitterMax = Math.max(1, Math.round(expDelay * 0.25));
        const jitter = Math.floor(Math.random() * jitterMax);
        return Math.min(MAX_BACKOFF_MS, expDelay + jitter);
      };

      const connect = () => {
        if (closed) return;
        const baseWsUrl = http.baseUrl.replace(/^http/, "ws") + "/ws";
        if (lastBaseWsUrl && lastBaseWsUrl !== baseWsUrl) {
          lastSeq = 0;
        }
        lastBaseWsUrl = baseWsUrl;
        const targetWsUrl = lastSeq > 0 ? `${baseWsUrl}?after_seq=${lastSeq}` : baseWsUrl;
        ws = new WebSocket(http.appendWsToken(targetWsUrl));
        ws.onopen = () => {
          reconnectAttempt = 0;
          onStateChange?.(true);
        };
        ws.onclose = () => {
          onStateChange?.(false);
          if (!closed) {
            retryTimer = window.setTimeout(connect, nextReconnectDelayMs());
          }
        };
        ws.onerror = () => ws?.close();
        ws.onmessage = (msg) => {
          try {
            const parsed = JSON.parse(String(msg.data)) as BusEvent & { seq?: number | null };
            if (typeof parsed.seq === "number" && Number.isFinite(parsed.seq) && parsed.seq > lastSeq) {
              lastSeq = parsed.seq;
            }
            onEvent(parsed);
          } catch {
            // ignore malformed frames
          }
        };
      };

      connect();

      return () => {
        closed = true;
        if (retryTimer !== undefined) window.clearTimeout(retryTimer);
        ws?.close();
      };
    },
  };
}
