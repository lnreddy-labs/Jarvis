import {
  getDaemonAuthHeaders,
  getDaemonBaseUrl,
  getDaemonConnection,
  getDaemonWsUrl,
  withDaemonTokenQuery,
} from "../lib/daemonConnection";

export class HttpError extends Error {
  constructor(
    public readonly status: number,
    public readonly body: string
  ) {
    super(`HTTP ${status}: ${body}`);
    this.name = "HttpError";
  }
}

export function getLocalApiToken(): string | null {
  const token = getDaemonConnection().apiToken.trim();
  return token ? token : null;
}

export function resolveDefaultBase(): string {
  return getDaemonBaseUrl();
}

// ---------------------------------------------------------------------------
// Active Daemon WebSocket Tracking (enables live reconnect on daemon switch)
// ---------------------------------------------------------------------------

const WS_TRACKER_INSTALLED = Symbol.for("jarvis.daemonWsTrackerInstalled");
const activeDaemonSockets = new Set<WebSocket>();
const mintedDaemonWsUrls = new Set<string>();

function ensureDaemonWebSocketTracker(): void {
  if (typeof window === "undefined" || typeof window.WebSocket !== "function") {
    return;
  }
  const win = window as unknown as Record<symbol, unknown>;
  if (win[WS_TRACKER_INSTALLED]) return;

  const NativeWebSocket = window.WebSocket;
  class TrackedDaemonWebSocket extends NativeWebSocket {
    constructor(url: string | URL, protocols?: string | string[]) {
      super(url, protocols);
      const urlStr = typeof url === "string" ? url : url.toString();
      if (mintedDaemonWsUrls.has(urlStr)) {
        activeDaemonSockets.add(this);
        this.addEventListener(
          "close",
          () => {
            activeDaemonSockets.delete(this);
          },
          { once: true }
        );
      }
    }
  }

  try {
    window.WebSocket = TrackedDaemonWebSocket as unknown as typeof WebSocket;
    win[WS_TRACKER_INSTALLED] = true;
  } catch {
    // Non-writable WebSocket global in restricted test environments; ignore.
  }
}

/**
 * Closes all currently open/connecting WebSockets opened against `jarvisd`
 * so auto-reconnecting event streams immediately switch to the newly configured daemon.
 */
export function reconnectDaemonWebSockets(): void {
  for (const ws of Array.from(activeDaemonSockets)) {
    activeDaemonSockets.delete(ws);
    try {
      if (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING) {
        ws.close(4000, "Daemon connection changed");
      }
    } catch {
      // ignore close errors on already-closing sockets
    }
  }
}

function extractWsPathAndQuery(rawUrl: string): string {
  try {
    const parsed = new URL(rawUrl);
    parsed.searchParams.delete("token");
    const qs = parsed.searchParams.toString();
    return `${parsed.pathname}${qs ? `?${qs}` : ""}`;
  } catch {
    return rawUrl.startsWith("/") ? rawUrl : "/ws";
  }
}

export class ApiTransport {
  private readonly fixedBaseUrl: string | null;

  constructor(baseUrl?: string) {
    const normalizedArg = baseUrl?.trim().replace(/\/+$/, "") || "";
    const currentDefault = getDaemonBaseUrl();
    this.fixedBaseUrl =
      normalizedArg && normalizedArg !== currentDefault ? normalizedArg : null;
    ensureDaemonWebSocketTracker();
  }

  get baseUrl(): string {
    return this.fixedBaseUrl ?? getDaemonBaseUrl();
  }

  appendWsToken(url: string): string {
    let resolved: string;
    if (this.fixedBaseUrl === null) {
      const pathAndQuery = extractWsPathAndQuery(url);
      resolved = getDaemonWsUrl(pathAndQuery);
    } else {
      resolved = withDaemonTokenQuery(url);
    }
    mintedDaemonWsUrls.add(resolved);
    if (mintedDaemonWsUrls.size > 32) {
      const oldest = mintedDaemonWsUrls.values().next().value;
      if (typeof oldest === "string") mintedDaemonWsUrls.delete(oldest);
    }
    return resolved;
  }

  withTokenQuery(url: string): string {
    if (this.fixedBaseUrl !== null && url.startsWith("/")) {
      return withDaemonTokenQuery(`${this.fixedBaseUrl}${url}`);
    }
    return withDaemonTokenQuery(url);
  }

  async request<T>(path: string, init?: RequestInit): Promise<T> {
    const headers = new Headers(init?.headers);
    const isFormData = typeof FormData !== "undefined" && init?.body instanceof FormData;
    if (!isFormData && !headers.has("Content-Type")) {
      headers.set("Content-Type", "application/json");
    }
    if (!headers.has("Authorization")) {
      const authHeaders = getDaemonAuthHeaders();
      if (authHeaders.Authorization) {
        headers.set("Authorization", authHeaders.Authorization);
      }
    }
    const resp = await fetch(`${this.baseUrl}${path}`, {
      ...init,
      headers,
    });
    if (!resp.ok) {
      const text = await resp.text();
      throw new HttpError(resp.status, text);
    }
    if (resp.status === 204) {
      return undefined as T;
    }
    return (await resp.json()) as T;
  }

  /**
   * Like `request`, but returns `fallback` cleanly when the daemon returns 404/405/501
   * (e.g., Phase 2/3/4 endpoints queried against an older jarvisd).
   */
  async requestOptional<T>(path: string, fallback: T, init?: RequestInit): Promise<T> {
    try {
      return await this.request<T>(path, init);
    } catch (err) {
      if (
        err instanceof HttpError &&
        (err.status === 404 || err.status === 405 || err.status === 501)
      ) {
        return fallback;
      }
      throw err;
    }
  }
}
