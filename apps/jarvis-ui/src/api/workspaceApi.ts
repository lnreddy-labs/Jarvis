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

    newBrowserTab(url?: string): Promise<BrowserTabInfo> {
      return http.request("/api/browser/tabs", {
        method: "POST",
        body: JSON.stringify({ url }),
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

    getBrowserWebSocketUrl(targetId: string): string {
      const url =
        http.baseUrl.replace(/^http/, "ws") + `/ws/browser/${encodeURIComponent(targetId)}`;
      return http.appendWsToken(url);
    },

    connectEventStream(
      onEvent: (event: BusEvent) => void,
      onStateChange?: (connected: boolean) => void
    ): () => void {
      const baseWsUrl = http.baseUrl.replace(/^http/, "ws") + "/ws";
      let closed = false;
      let ws: WebSocket | null = null;
      let retryTimer: number | undefined;

      const connect = () => {
        if (closed) return;
        ws = new WebSocket(http.appendWsToken(baseWsUrl));
        ws.onopen = () => onStateChange?.(true);
        ws.onclose = () => {
          onStateChange?.(false);
          if (!closed) {
            retryTimer = window.setTimeout(connect, 2500);
          }
        };
        ws.onerror = () => ws?.close();
        ws.onmessage = (msg) => {
          try {
            const parsed = JSON.parse(String(msg.data)) as BusEvent;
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
