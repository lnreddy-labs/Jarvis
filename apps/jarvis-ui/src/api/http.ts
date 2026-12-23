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
  try {
    if (typeof window === "undefined") return null;
    const raw = window.localStorage?.getItem("jarvis_api_token");
    const trimmed = raw?.trim();
    return trimmed ? trimmed : null;
  } catch {
    return null;
  }
}

export function resolveDefaultBase(): string {
  if (typeof window !== "undefined") {
    const isTauri = "__TAURI_INTERNALS__" in window || "__TAURI__" in window;
    if (!isTauri) {
      return window.location.origin;
    }
  }
  return "http://127.0.0.1:4789";
}

export class ApiTransport {
  constructor(public readonly baseUrl: string = resolveDefaultBase()) {}

  appendWsToken(url: string): string {
    const token = getLocalApiToken();
    if (!token) return url;
    const sep = url.includes("?") ? "&" : "?";
    return `${url}${sep}token=${encodeURIComponent(token)}`;
  }

  async request<T>(path: string, init?: RequestInit): Promise<T> {
    const headers = new Headers(init?.headers);
    if (!headers.has("Content-Type")) {
      headers.set("Content-Type", "application/json");
    }
    const token = getLocalApiToken();
    if (token && !headers.has("Authorization")) {
      headers.set("Authorization", `Bearer ${token}`);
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
