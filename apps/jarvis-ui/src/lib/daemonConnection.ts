export type DaemonMode = "local" | "remote";

export interface DaemonConnectionProfile {
  mode: DaemonMode;
  remoteUrl: string;
  apiToken: string;
}

export type DaemonConnectionTestStatus =
  | "ok"
  | "unauthorized"
  | "unreachable"
  | "invalid_url"
  | "error";

export interface DaemonConnectionTestResult {
  ok: boolean;
  reachable: boolean;
  authOk: boolean;
  status: DaemonConnectionTestStatus;
  latencyMs: number | null;
  resolvedUrl: string;
  version?: string;
  defaultProvider?: string;
  bindAddr?: string;
  authRequired?: boolean;
  message: string;
}

export const DAEMON_CONNECTION_STORAGE_KEY = "jarvis.daemon.connection.v1";
const LEGACY_TOKEN_STORAGE_KEY = "jarvis_api_token";
export const DEFAULT_LOCAL_DAEMON_URL = "http://127.0.0.1:4789";

const VITE_DEV_PROXY_PORTS = new Set(["1420", "3000", "5173"]);

export interface DaemonDisplayEndpoint {
  /** User-facing daemon URL (resolves Vite dev proxy origins to the actual local daemon URL). */
  url: string;
  /** True when local browser requests are proxied through Vite dev server. */
  viaDevProxy: boolean;
  /** The dev-server origin forwarding /api and /ws when viaDevProxy is true. */
  proxyOrigin?: string;
}

const DEFAULT_PROFILE: DaemonConnectionProfile = {
  mode: "local",
  remoteUrl: "",
  apiToken: "",
};

type DaemonConnectionListener = (profile: DaemonConnectionProfile) => void;
const listeners = new Set<DaemonConnectionListener>();

function isTauriRuntime(): boolean {
  if (typeof window === "undefined") return false;
  return "__TAURI_INTERNALS__" in window || "__TAURI__" in window;
}

function readViteDefaultDaemonUrl(): string | null {
  try {
    const env = (import.meta as { env?: Record<string, unknown> }).env;
    const raw =
      (typeof env?.VITE_JARVIS_DAEMON_URL === "string" && env.VITE_JARVIS_DAEMON_URL) ||
      (typeof env?.VITE_DAEMON_URL === "string" && env.VITE_DAEMON_URL) ||
      "";
    const normalized = normalizeDaemonUrl(raw);
    return normalized || null;
  } catch {
    return null;
  }
}

/**
 * Normalizes a user-supplied daemon base URL:
 * - trims whitespace
 * - strips trailing slashes
 * - preserves explicit `http://` or `https://` scheme (lowercased)
 * - prefixes `http://` when a bare host[:port] without scheme is provided
 */
export function normalizeDaemonUrl(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";

  const hasScheme = /^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//.test(trimmed);
  const candidate = hasScheme ? trimmed : `http://${trimmed}`;

  try {
    const parsed = new URL(candidate);
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
      return trimmed.replace(/\/+$/, "");
    }
    const cleanPath = parsed.pathname.replace(/\/+$/, "");
    return `${parsed.protocol}//${parsed.host}${cleanPath}`;
  } catch {
    return trimmed.replace(/\/+$/, "");
  }
}

export function validateDaemonUrl(
  raw: string
): { ok: true; url: string } | { ok: false; error: string } {
  const trimmed = raw.trim();
  if (!trimmed) {
    return { ok: false, error: "Enter a Remote Daemon URL (e.g. http://host.ts.net:4789)." };
  }

  const normalized = normalizeDaemonUrl(trimmed);
  try {
    const parsed = new URL(normalized);
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
      return {
        ok: false,
        error: "Daemon URL must use http:// or https://.",
      };
    }
    if (!parsed.hostname) {
      return { ok: false, error: "Daemon URL must include a hostname or IP address." };
    }
    return { ok: true, url: normalized };
  } catch {
    return {
      ok: false,
      error: "Invalid URL format. Example: https://my-pc.ts.net:4789 or http://192.168.1.50:4789",
    };
  }
}

/**
 * Resolves the default local daemon URL (Vite env override, browser origin when served
 * by Vite/reverse-proxy, or `http://127.0.0.1:4789` in Tauri desktop).
 */
export function getLocalDaemonBaseUrl(): string {
  const envUrl = readViteDefaultDaemonUrl();
  if (envUrl) return envUrl;

  if (typeof window !== "undefined") {
    if (!isTauriRuntime() && window.location?.origin) {
      return window.location.origin.replace(/\/+$/, "");
    }
  }
  return DEFAULT_LOCAL_DAEMON_URL;
}

function readLegacyToken(): string {
  try {
    if (typeof window === "undefined") return "";
    return window.localStorage?.getItem(LEGACY_TOKEN_STORAGE_KEY)?.trim() ?? "";
  } catch {
    return "";
  }
}

function syncLegacyToken(token: string): void {
  try {
    if (typeof window === "undefined" || !window.localStorage) return;
    const trimmed = token.trim();
    if (trimmed) {
      window.localStorage.setItem(LEGACY_TOKEN_STORAGE_KEY, trimmed);
    } else {
      window.localStorage.removeItem(LEGACY_TOKEN_STORAGE_KEY);
    }
  } catch {
    // ignore storage quota/privacy errors
  }
}

function sanitizeProfile(raw: Partial<DaemonConnectionProfile> | null | undefined): DaemonConnectionProfile {
  const mode: DaemonMode = raw?.mode === "remote" ? "remote" : "local";
  const remoteUrl = typeof raw?.remoteUrl === "string" ? normalizeDaemonUrl(raw.remoteUrl) : "";
  const apiToken = typeof raw?.apiToken === "string" ? raw.apiToken.trim() : "";
  return { mode, remoteUrl, apiToken };
}

export function getDaemonConnection(): DaemonConnectionProfile {
  try {
    if (typeof window === "undefined" || !window.localStorage) {
      return { ...DEFAULT_PROFILE };
    }
    const stored = window.localStorage.getItem(DAEMON_CONNECTION_STORAGE_KEY);
    if (!stored) {
      const legacyToken = readLegacyToken();
      return {
        mode: "local",
        remoteUrl: "",
        apiToken: legacyToken,
      };
    }
    const parsed = JSON.parse(stored) as Partial<DaemonConnectionProfile>;
    const profile = sanitizeProfile(parsed);
    if (!profile.apiToken) {
      const legacyToken = readLegacyToken();
      if (legacyToken) {
        profile.apiToken = legacyToken;
      }
    }
    return profile;
  } catch {
    return { ...DEFAULT_PROFILE };
  }
}

function notifyListeners(profile: DaemonConnectionProfile): void {
  for (const listener of listeners) {
    try {
      listener(profile);
    } catch {
      // ignore subscriber errors
    }
  }
}

export function saveDaemonConnection(
  profile: Partial<DaemonConnectionProfile>
): DaemonConnectionProfile {
  const current = getDaemonConnection();
  const next = sanitizeProfile({
    mode: profile.mode ?? current.mode,
    remoteUrl: profile.remoteUrl !== undefined ? profile.remoteUrl : current.remoteUrl,
    apiToken: profile.apiToken !== undefined ? profile.apiToken : current.apiToken,
  });

  try {
    if (typeof window !== "undefined" && window.localStorage) {
      window.localStorage.setItem(DAEMON_CONNECTION_STORAGE_KEY, JSON.stringify(next));
    }
  } catch {
    // ignore storage errors
  }
  syncLegacyToken(next.apiToken);
  notifyListeners(next);
  return next;
}

export function resetDaemonConnection(): DaemonConnectionProfile {
  const clean: DaemonConnectionProfile = { ...DEFAULT_PROFILE };
  try {
    if (typeof window !== "undefined" && window.localStorage) {
      window.localStorage.removeItem(DAEMON_CONNECTION_STORAGE_KEY);
    }
  } catch {
    // ignore storage errors
  }
  syncLegacyToken("");
  notifyListeners(clean);
  return clean;
}

export function subscribeDaemonConnection(listener: DaemonConnectionListener): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function getDaemonBaseUrl(profile?: DaemonConnectionProfile): string {
  const active = profile ?? getDaemonConnection();
  if (active.mode === "remote") {
    const validated = validateDaemonUrl(active.remoteUrl);
    if (validated.ok) {
      return validated.url;
    }
  }
  return getLocalDaemonBaseUrl();
}

/**
 * Returns true when `url` is a local Vite dev-server origin (e.g. 127.0.0.1:1420,
 * localhost:1420, 127.0.0.1:3000, localhost:3000) that proxies `/api` and `/ws`
 * to the local `jarvisd` daemon.
 */
export function isLocalDevProxyOrigin(url: string): boolean {
  try {
    const parsed = new URL(url);
    const host = parsed.hostname.toLowerCase();
    const isLoopback = host === "127.0.0.1" || host === "localhost" || host === "::1" || host === "[::1]";
    return isLoopback && VITE_DEV_PROXY_PORTS.has(parsed.port);
  } catch {
    return false;
  }
}

function formatLocalBindAddrAsUrl(bindAddr?: string | null): string {
  const trimmed = bindAddr?.trim();
  if (!trimmed) return DEFAULT_LOCAL_DAEMON_URL;
  const hostPort = trimmed
    .replace(/^https?:\/\//i, "")
    .replace(/^0\.0\.0\.0(?=:|$)/, "127.0.0.1")
    .replace(/^\[::\](?=:|$)/, "127.0.0.1");
  return normalizeDaemonUrl(hostPort) || DEFAULT_LOCAL_DAEMON_URL;
}

/**
 * Resolves the user-facing daemon endpoint for UI display.
 * When in `local` mode behind the Vite dev proxy (e.g. `http://127.0.0.1:1420`),
 * this returns `http://127.0.0.1:4789` (or the daemon's reported bind address)
 * with `viaDevProxy: true`, while actual `fetch()` / WS calls still use `getDaemonBaseUrl()`.
 */
export function getDaemonDisplayEndpoint(
  profile?: DaemonConnectionProfile,
  daemonBindAddr?: string | null
): DaemonDisplayEndpoint {
  const active = profile ?? getDaemonConnection();
  if (active.mode === "remote") {
    const validated = validateDaemonUrl(active.remoteUrl);
    if (validated.ok) {
      return { url: validated.url, viaDevProxy: false };
    }
  }

  const envUrl = readViteDefaultDaemonUrl();
  if (envUrl) {
    return { url: envUrl, viaDevProxy: false };
  }

  const rawLocal = getLocalDaemonBaseUrl();
  if (!isTauriRuntime() && isLocalDevProxyOrigin(rawLocal)) {
    return {
      url: formatLocalBindAddrAsUrl(daemonBindAddr),
      viaDevProxy: true,
      proxyOrigin: rawLocal,
    };
  }

  return { url: rawLocal, viaDevProxy: false };
}

/**
 * Formats a daemon URL as compact `host:port` (dropping `http://` / `https://`) for status bars.
 */
export function formatCompactDaemonHost(url: string): string {
  return url.replace(/^https?:\/\//i, "").replace(/\/+$/, "");
}

export function getDaemonAuthHeaders(profile?: DaemonConnectionProfile): Record<string, string> {
  const active = profile ?? getDaemonConnection();
  const token = active.apiToken.trim();
  return token ? { Authorization: `Bearer ${token}` } : {};
}

/**
 * Appends `?token=<encoded>` (or `&token=<encoded>`) to a URL for transports that cannot
 * attach custom HTTP headers (WebSockets, EventSource/SSE, `<audio>`, `<img src>`, downloads).
 * Relative paths beginning with `/` are resolved against the active daemon base URL.
 */
export function withDaemonTokenQuery(url: string, profile?: DaemonConnectionProfile): string {
  const active = profile ?? getDaemonConnection();
  let resolved = url.trim();
  if (resolved.startsWith("/")) {
    resolved = `${getDaemonBaseUrl(active)}${resolved}`;
  }
  const token = active.apiToken.trim();
  if (!token) return resolved;

  const hashIdx = resolved.indexOf("#");
  const basePart = hashIdx >= 0 ? resolved.slice(0, hashIdx) : resolved;
  const hashPart = hashIdx >= 0 ? resolved.slice(hashIdx) : "";

  if (/[?&]token=/.test(basePart)) {
    return resolved;
  }
  const sep = basePart.includes("?") ? "&" : "?";
  return `${basePart}${sep}token=${encodeURIComponent(token)}${hashPart}`;
}

/**
 * Builds a WebSocket URL (`ws://` for `http://`, `wss://` for `https://`) for the active
 * daemon and appends `?token=<encoded>` when an API token is configured.
 */
export function getDaemonWsUrl(path = "/ws", profile?: DaemonConnectionProfile): string {
  const active = profile ?? getDaemonConnection();
  const baseUrl = getDaemonBaseUrl(active);
  const wsBase = baseUrl.replace(/^https:/i, "wss:").replace(/^http:/i, "ws:");
  const cleanPath = path.startsWith("/") ? path : `/${path}`;
  return withDaemonTokenQuery(`${wsBase}${cleanPath}`, active);
}

function extractApiErrorDetail(body: string): string {
  const trimmed = body.trim();
  if (!trimmed) return "";
  try {
    const parsed = JSON.parse(trimmed) as { error?: unknown; message?: unknown };
    if (typeof parsed.error === "string" && parsed.error.trim()) return parsed.error.trim();
    if (typeof parsed.message === "string" && parsed.message.trim()) return parsed.message.trim();
  } catch {
    // non-JSON response body
  }
  return trimmed.slice(0, 180);
}

/**
 * Tests reachability (`GET /api/health` with latency measurement) AND authentication
 * (`GET /api/settings` with optional Bearer token) against a candidate daemon URL.
 */
export async function testDaemonConnection(
  url: string,
  token = "",
  signal?: AbortSignal
): Promise<DaemonConnectionTestResult> {
  const rawInput = url.trim();
  let resolvedUrl: string;
  if (!rawInput) {
    resolvedUrl = getLocalDaemonBaseUrl();
  } else {
    const validated = validateDaemonUrl(rawInput);
    if (!validated.ok) {
      return {
        ok: false,
        reachable: false,
        authOk: false,
        status: "invalid_url",
        latencyMs: null,
        resolvedUrl: rawInput,
        message: validated.error,
      };
    }
    resolvedUrl = validated.url;
  }

  const controller = new AbortController();
  const timeoutId =
    typeof window !== "undefined" ? window.setTimeout(() => controller.abort(), 8000) : undefined;
  const onExternalAbort = () => controller.abort();
  signal?.addEventListener("abort", onExternalAbort, { once: true });

  const startMs = typeof performance !== "undefined" ? performance.now() : Date.now();

  try {
    // 1. Reachability + latency check via unauthenticated /api/health
    let healthResp: Response;
    try {
      healthResp = await fetch(`${resolvedUrl}/api/health`, {
        method: "GET",
        headers: { Accept: "application/json" },
        signal: controller.signal,
      });
    } catch (err) {
      const timedOut = controller.signal.aborted && !signal?.aborted;
      const errText = err instanceof Error ? err.message : "Network error";
      return {
        ok: false,
        reachable: false,
        authOk: false,
        status: "unreachable",
        latencyMs: null,
        resolvedUrl,
        message: timedOut
          ? `Connection timed out reaching ${resolvedUrl} — check host, port, firewall, or Tailscale.`
          : `Unreachable (${errText}) — verify jarvisd is running and bind_addr allows remote access.`,
      };
    }

    const endMs = typeof performance !== "undefined" ? performance.now() : Date.now();
    const latencyMs = Math.max(1, Math.round(endMs - startMs));

    if (!healthResp.ok) {
      const detail = extractApiErrorDetail(await healthResp.text().catch(() => ""));
      return {
        ok: false,
        reachable: false,
        authOk: false,
        status: "error",
        latencyMs,
        resolvedUrl,
        message: `Health check failed (HTTP ${healthResp.status})${detail ? `: ${detail}` : ""}`,
      };
    }

    let version: string | undefined;
    let defaultProvider: string | undefined;
    try {
      const healthJson = (await healthResp.json()) as {
        version?: unknown;
        default_provider?: unknown;
      };
      if (typeof healthJson.version === "string") version = healthJson.version;
      if (typeof healthJson.default_provider === "string") {
        defaultProvider = healthJson.default_provider;
      }
    } catch {
      return {
        ok: false,
        reachable: false,
        authOk: false,
        status: "error",
        latencyMs,
        resolvedUrl,
        message: `Endpoint responded (HTTP ${healthResp.status}) but did not return valid Jarvis health JSON.`,
      };
    }

    // 2. Authentication verification via protected /api/settings
    const authHeaders: Record<string, string> = { Accept: "application/json" };
    const trimmedToken = token.trim();
    if (trimmedToken) {
      authHeaders.Authorization = `Bearer ${trimmedToken}`;
    }

    let settingsResp: Response;
    try {
      settingsResp = await fetch(`${resolvedUrl}/api/settings`, {
        method: "GET",
        headers: authHeaders,
        signal: controller.signal,
      });
    } catch (err) {
      const errText = err instanceof Error ? err.message : "Network error";
      return {
        ok: false,
        reachable: true,
        authOk: false,
        status: "error",
        latencyMs,
        resolvedUrl,
        version,
        defaultProvider,
        message: `Health check succeeded (${latencyMs} ms), but /api/settings failed (${errText}). Check CORS allowed_origins if using a browser.`,
      };
    }

    if (settingsResp.status === 401 || settingsResp.status === 403) {
      return {
        ok: false,
        reachable: true,
        authOk: false,
        status: "unauthorized",
        latencyMs,
        resolvedUrl,
        version,
        defaultProvider,
        authRequired: true,
        message: trimmedToken
          ? "401 Unauthorized — token rejected; verify JARVIS_API_TOKEN matches the daemon."
          : "401 Unauthorized — this daemon requires JARVIS_API_TOKEN.",
      };
    }

    if (!settingsResp.ok) {
      const detail = extractApiErrorDetail(await settingsResp.text().catch(() => ""));
      return {
        ok: false,
        reachable: true,
        authOk: false,
        status: "error",
        latencyMs,
        resolvedUrl,
        version,
        defaultProvider,
        message: `Settings check failed (HTTP ${settingsResp.status})${detail ? `: ${detail}` : ""}`,
      };
    }

    let bindAddr: string | undefined;
    let authRequired: boolean | undefined;
    try {
      const settingsJson = (await settingsResp.json()) as {
        daemon?: { bind_addr?: unknown };
        security?: { api_token_configured?: unknown };
      };
      if (typeof settingsJson.daemon?.bind_addr === "string") {
        bindAddr = settingsJson.daemon.bind_addr;
      }
      if (typeof settingsJson.security?.api_token_configured === "boolean") {
        authRequired = settingsJson.security.api_token_configured;
      }
    } catch {
      // optional metadata
    }

    const versionLabel = version ? `jarvisd v${version}` : "jarvisd";
    const authLabel = authRequired ? "Bearer auth verified" : "Connected";
    return {
      ok: true,
      reachable: true,
      authOk: true,
      status: "ok",
      latencyMs,
      resolvedUrl,
      version,
      defaultProvider,
      bindAddr,
      authRequired,
      message: `${authLabel} · ${versionLabel} (${latencyMs} ms)`,
    };
  } finally {
    if (timeoutId !== undefined && typeof window !== "undefined") {
      window.clearTimeout(timeoutId);
    }
    signal?.removeEventListener("abort", onExternalAbort);
  }
}
