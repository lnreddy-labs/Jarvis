import { jarvisClient } from "../lib/client";
import { emitToast } from "../lib/toast";
import type {
  BrowserActionSnapshot,
  BrowserControlOwner,
  BrowserStatus,
  BusEvent,
  ImageAttachment,
} from "../types/jarvis";
import { activityStore } from "./activityStore";
import { createStore, useStore } from "./createStore";
import { navigationActions, navigationStore } from "./navigationStore";

const STAGE_WIDTH_STORAGE_KEY = "jarvis.browserStage.width";
const AUTO_OPEN_STORAGE_KEY = "jarvis.browserStage.autoOpen";
const DEFAULT_STAGE_WIDTH = 560;
const MIN_STAGE_WIDTH = 360;
const AGENT_BROWSING_EXPIRE_MS = 20_000;
const STATUS_SYNC_INTERVAL_MS = 4_000;
const LIVE_EVENT_MAX_AGE_MS = 15_000;

export interface PendingChatScreenshot {
  id: string;
  attachment: ImageAttachment;
  prompt?: string;
}

export interface BrowserState {
  stageOpen: boolean;
  stageWidth: number;
  stageMaximized: boolean;
  autoOpenOnAgentBrowse: boolean;
  pipDismissed: boolean;
  status: BrowserStatus | null;
  isAgentBrowsing: boolean;
  activeDomain: string | null;
  liveActionLabel: string | null;
  liveActionAgent: string | null;
  liveActionUpdatedAt: number;
  controlOwner: BrowserControlOwner;
  needsHumanControl: boolean;
  handoffReason: string | null;
  handoffUrl: string | null;
  handoffAgentId: string | null;
  controlBusy: boolean;
  popoutBusy: boolean;
  pendingChatScreenshot: PendingChatScreenshot | null;
}

export function clampBrowserStageWidth(width: number): number {
  const maxWidth =
    typeof window !== "undefined"
      ? Math.max(760, Math.floor(window.innerWidth * 0.78))
      : 1200;
  return Math.max(MIN_STAGE_WIDTH, Math.min(maxWidth, Math.round(width)));
}

function readInitialStageWidth(): number {
  if (typeof window === "undefined") return DEFAULT_STAGE_WIDTH;
  try {
    const saved = Number(window.localStorage.getItem(STAGE_WIDTH_STORAGE_KEY));
    if (Number.isFinite(saved) && saved >= MIN_STAGE_WIDTH) {
      return clampBrowserStageWidth(saved);
    }
  } catch {
    // ignore storage errors
  }
  return DEFAULT_STAGE_WIDTH;
}

function readInitialAutoOpen(): boolean {
  if (typeof window === "undefined") return false;
  try {
    return window.localStorage.getItem(AUTO_OPEN_STORAGE_KEY) === "true";
  } catch {
    return false;
  }
}

function readInitialOpenFromDeepLink(): boolean {
  if (typeof window === "undefined") return false;
  try {
    const params = new URLSearchParams(window.location.search);
    const surface = (params.get("surface") ?? "").trim().toLowerCase();
    const tab = (params.get("tab") ?? "").trim().toLowerCase();
    return surface === "browser" || tab === "browser";
  } catch {
    return false;
  }
}

export function extractDomain(rawUrl?: string | null): string | null {
  const trimmed = (rawUrl ?? "").trim();
  if (!trimmed || trimmed === "about:blank") return null;
  try {
    const u = new URL(trimmed);
    if (u.protocol !== "http:" && u.protocol !== "https:") {
      return u.hostname || null;
    }
    const host = u.hostname.replace(/^www\./i, "");
    if (!host) return null;
    const isLocal =
      host === "localhost" || host === "127.0.0.1" || host === "0.0.0.0" || host === "[::1]";
    return isLocal && u.port ? `${host}:${u.port}` : host;
  } catch {
    return null;
  }
}

function isBrowserToolName(toolName: string): boolean {
  const lower = toolName.trim().toLowerCase();
  if (!lower) return false;
  return (
    lower.startsWith("playwright") ||
    lower.startsWith("browser_") ||
    lower.includes("__browser_") ||
    lower.includes("mcp_playwright") ||
    lower === "jarvis_browser_request_handoff"
  );
}

function humanizeBrowserTool(toolName?: string | null, url?: string | null): string {
  const lower = (toolName ?? "").trim().toLowerCase();
  const domain = extractDomain(url);
  if (lower.includes("navigate") || lower.includes("goto")) {
    return domain ? `Navigating to ${domain}…` : "Navigating…";
  }
  if (lower.includes("click")) return "Clicking element…";
  if (lower.includes("type") || lower.includes("fill")) return "Filling form field…";
  if (lower.includes("snapshot") || lower.includes("screenshot")) return "Capturing screenshot…";
  if (lower.includes("scroll")) return "Scrolling page…";
  if (lower.includes("wait")) return "Waiting for page…";
  if (lower.includes("tab")) return "Switching browser tab…";
  if (lower.includes("eval") || lower.includes("script")) return "Inspecting page…";
  return domain ? `Browsing ${domain}…` : "Browsing…";
}

function normalizeControlOwner(raw?: string | null): BrowserControlOwner {
  return raw === "human" ? "human" : "agent";
}

export const browserStore = createStore<BrowserState>({
  stageOpen: readInitialOpenFromDeepLink(),
  stageWidth: readInitialStageWidth(),
  stageMaximized: false,
  autoOpenOnAgentBrowse: readInitialAutoOpen(),
  pipDismissed: false,
  status: null,
  isAgentBrowsing: false,
  activeDomain: null,
  liveActionLabel: null,
  liveActionAgent: null,
  liveActionUpdatedAt: 0,
  controlOwner: "agent",
  needsHumanControl: false,
  handoffReason: null,
  handoffUrl: null,
  handoffAgentId: null,
  controlBusy: false,
  popoutBusy: false,
  pendingChatScreenshot: null,
});

let browsingExpireTimer: number | undefined;
let debouncedRefreshTimer: number | undefined;
let statusPollTimer: number | undefined;
let refreshInFlight = false;
let lastAutoOpenedHandoffKey: string | null = null;

function scheduleBrowsingExpiry(delayMs = AGENT_BROWSING_EXPIRE_MS) {
  if (typeof window === "undefined") return;
  if (browsingExpireTimer !== undefined) {
    window.clearTimeout(browsingExpireTimer);
  }
  browsingExpireTimer = window.setTimeout(() => {
    browsingExpireTimer = undefined;
    const cur = browserStore.getState();
    if (!cur.isAgentBrowsing) return;
    if (Date.now() - cur.liveActionUpdatedAt >= AGENT_BROWSING_EXPIRE_MS - 250) {
      browserStore.setState({ isAgentBrowsing: false });
      updateStatusPolling();
    }
  }, delayMs);
}

function scheduleDebouncedStatusRefresh(delayMs = 800) {
  if (typeof window === "undefined") return;
  if (debouncedRefreshTimer !== undefined) return;
  debouncedRefreshTimer = window.setTimeout(() => {
    debouncedRefreshTimer = undefined;
    void browserActions.refreshStatus();
  }, delayMs);
}

function updateStatusPolling() {
  if (typeof window === "undefined") return;
  const s = browserStore.getState();
  const shouldPoll = s.stageOpen || s.isAgentBrowsing || s.needsHumanControl;
  if (shouldPoll && statusPollTimer === undefined) {
    statusPollTimer = window.setInterval(() => {
      void browserActions.refreshStatus();
    }, STATUS_SYNC_INTERVAL_MS);
  } else if (!shouldPoll && statusPollTimer !== undefined) {
    window.clearInterval(statusPollTimer);
    statusPollTimer = undefined;
  }
}

function applyBrowserStatus(status: BrowserStatus) {
  const activeTab =
    status.tabs.find((t) => t.id === status.active_target_id) ?? status.tabs[0] ?? null;
  const controlOwner = normalizeControlOwner(status.control_owner);
  const lastAction = status.last_action ?? null;
  const now = Date.now();
  const actionAgeMs =
    lastAction && typeof lastAction.timestamp_ms === "number"
      ? now - lastAction.timestamp_ms
      : Number.POSITIVE_INFINITY;
  const hasFreshAction =
    status.running && controlOwner === "agent" && actionAgeMs >= -5_000 && actionAgeMs < AGENT_BROWSING_EXPIRE_MS;

  browserStore.setState((prev) => {
    const resolvedDomain =
      extractDomain(status.handoff_url) ??
      extractDomain(activeTab?.url) ??
      extractDomain(lastAction?.url) ??
      (status.running ? prev.activeDomain : null);

    if (!status.running) {
      return {
        ...prev,
        status,
        isAgentBrowsing: false,
        activeDomain: null,
        liveActionLabel: null,
        liveActionAgent: null,
        controlOwner: "agent",
        needsHumanControl: false,
        handoffReason: null,
        handoffUrl: null,
        handoffAgentId: null,
      };
    }

    const nextNeedsHuman =
      controlOwner === "human"
        ? Boolean(status.handoff_reason || prev.needsHumanControl)
        : false;

    const nextIsBrowsing =
      controlOwner === "human"
        ? false
        : hasFreshAction
          ? true
          : prev.isAgentBrowsing && now - prev.liveActionUpdatedAt < AGENT_BROWSING_EXPIRE_MS;

    return {
      ...prev,
      status,
      activeDomain: resolvedDomain,
      controlOwner,
      needsHumanControl: nextNeedsHuman,
      handoffReason:
        controlOwner === "human" ? (status.handoff_reason ?? prev.handoffReason) : null,
      handoffUrl: controlOwner === "human" ? (status.handoff_url ?? prev.handoffUrl) : null,
      handoffAgentId:
        controlOwner === "human" ? (status.handoff_agent_id ?? prev.handoffAgentId) : null,
      isAgentBrowsing: nextIsBrowsing,
      liveActionLabel:
        hasFreshAction && lastAction?.label ? lastAction.label : prev.liveActionLabel,
      liveActionAgent:
        hasFreshAction && lastAction?.agent_id ? lastAction.agent_id : prev.liveActionAgent,
      liveActionUpdatedAt:
        hasFreshAction && lastAction?.timestamp_ms
          ? Math.max(prev.liveActionUpdatedAt, lastAction.timestamp_ms)
          : prev.liveActionUpdatedAt,
    };
  });

  if (hasFreshAction) {
    scheduleBrowsingExpiry(Math.max(1_000, AGENT_BROWSING_EXPIRE_MS - Math.max(0, actionAgeMs)));
  }
  const latest = browserStore.getState();
  const nav = navigationStore.getState();
  if (!latest.needsHumanControl) {
    lastAutoOpenedHandoffKey = null;
  } else {
    const handoffKey = `${latest.handoffReason ?? ""}|${latest.handoffUrl ?? ""}`;
    if (
      handoffKey !== lastAutoOpenedHandoffKey &&
      !latest.stageOpen &&
      !nav.isMobile &&
      nav.activeSurface === "chat"
    ) {
      lastAutoOpenedHandoffKey = handoffKey;
      browserActions.openStage();
      return;
    }
  }
  updateStatusPolling();
}

export const browserActions = {
  openStage(opts?: { navigateToChat?: boolean }) {
    const nav = navigationStore.getState();
    if (nav.inspectorOpen) {
      navigationActions.setInspectorOpen(false);
    }
    if (nav.isMobile && nav.sidebarOpen) {
      navigationActions.setSidebarOpen(false);
    }
    if (opts?.navigateToChat && nav.activeSurface !== "chat") {
      navigationActions.openSurface("chat");
    }
    browserStore.setState({
      stageOpen: true,
      pipDismissed: false,
    });
    updateStatusPolling();
    void browserActions.refreshStatus();
  },

  closeStage() {
    browserStore.setState({
      stageOpen: false,
      stageMaximized: false,
    });
    updateStatusPolling();
  },

  toggleStage() {
    if (browserStore.getState().stageOpen) {
      browserActions.closeStage();
    } else {
      browserActions.openStage();
    }
  },

  setStageWidth(width: number, persist = false) {
    const clamped = clampBrowserStageWidth(width);
    browserStore.setState({ stageWidth: clamped });
    if (persist && typeof window !== "undefined") {
      try {
        window.localStorage.setItem(STAGE_WIDTH_STORAGE_KEY, String(clamped));
      } catch {
        // ignore
      }
    }
  },

  toggleStageMaximized() {
    const cur = browserStore.getState();
    if (!cur.stageOpen) {
      const nav = navigationStore.getState();
      if (nav.inspectorOpen) navigationActions.setInspectorOpen(false);
      if (nav.isMobile && nav.sidebarOpen) navigationActions.setSidebarOpen(false);
      browserStore.setState({
        stageOpen: true,
        stageMaximized: true,
        pipDismissed: false,
      });
      updateStatusPolling();
      void browserActions.refreshStatus();
      return;
    }
    browserStore.setState({ stageMaximized: !cur.stageMaximized });
  },

  setAutoOpen(value: boolean) {
    browserStore.setState({ autoOpenOnAgentBrowse: value });
    if (typeof window !== "undefined") {
      try {
        window.localStorage.setItem(AUTO_OPEN_STORAGE_KEY, value ? "true" : "false");
      } catch {
        // ignore
      }
    }
  },

  dismissPiP() {
    browserStore.setState({ pipDismissed: true });
  },

  setStatus(status: BrowserStatus) {
    applyBrowserStatus(status);
  },

  async refreshStatus(): Promise<BrowserStatus | null> {
    if (refreshInFlight) return browserStore.getState().status;
    refreshInFlight = true;
    try {
      const s = await jarvisClient.getBrowserStatus();
      applyBrowserStatus(s);
      return s;
    } catch {
      return null;
    } finally {
      refreshInFlight = false;
    }
  },

  async takeControl(
    reason?: string,
    opts?: { url?: string; threadId?: string; agentId?: string }
  ): Promise<BrowserStatus | null> {
    browserStore.setState({ controlBusy: true });
    try {
      const s = await jarvisClient.browserTakeover({
        reason: reason?.trim() || undefined,
        url: opts?.url,
        thread_id: opts?.threadId,
        agent_id: opts?.agentId,
      });
      applyBrowserStatus(s);
      browserStore.setState((prev) => ({
        ...prev,
        controlOwner: "human",
        isAgentBrowsing: false,
        handoffReason: reason?.trim() || prev.handoffReason,
      }));
      if (!browserStore.getState().stageOpen) {
        browserActions.openStage();
      }
      return s;
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Could not take browser control",
        detail: err instanceof Error ? err.message : String(err),
      });
      return null;
    } finally {
      browserStore.setState({ controlBusy: false });
    }
  },

  async handBack(note?: string): Promise<BrowserStatus | null> {
    browserStore.setState({ controlBusy: true });
    try {
      const trimmed = note?.trim();
      const s = await jarvisClient.browserHandback(trimmed ? { note: trimmed } : {});
      applyBrowserStatus(s);
      browserStore.setState({
        controlOwner: "agent",
        needsHumanControl: false,
        handoffReason: null,
        handoffUrl: null,
        handoffAgentId: null,
      });
      emitToast({
        kind: "ok",
        title: "Handed control back to Jarvis",
        detail: trimmed || undefined,
      });
      return s;
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Could not hand back browser control",
        detail: err instanceof Error ? err.message : String(err),
      });
      return null;
    } finally {
      browserStore.setState({ controlBusy: false });
    }
  },

  async togglePopout(headed?: boolean): Promise<BrowserStatus | null> {
    const cur = browserStore.getState();
    const nextHeaded = headed !== undefined ? headed : !(cur.status?.headed ?? false);
    browserStore.setState({ popoutBusy: true });
    try {
      const s = await jarvisClient.browserPopout(nextHeaded);
      applyBrowserStatus(s);
      emitToast({
        kind: "ok",
        title: nextHeaded ? "Opened native browser window" : "Returned browser to background",
        detail: nextHeaded
          ? "Logins & passkeys stay synced with Jarvis."
          : "Live screencast continues in the stage.",
      });
      return s;
    } catch (err) {
      emitToast({
        kind: "err",
        title: nextHeaded ? "Could not pop out browser" : "Could not return browser to background",
        detail: err instanceof Error ? err.message : String(err),
      });
      return null;
    } finally {
      browserStore.setState({ popoutBusy: false });
    }
  },

  stageScreenshotForChat(attachment: ImageAttachment, prompt?: string) {
    const id = `snap_chat_${Date.now()}_${Math.random().toString(36).slice(2, 6)}`;
    browserStore.setState({
      pendingChatScreenshot: {
        id,
        attachment,
        prompt,
      },
    });
    if (navigationStore.getState().activeSurface !== "chat") {
      navigationActions.openSurface("chat");
    }
  },

  consumePendingChatScreenshot() {
    if (browserStore.getState().pendingChatScreenshot !== null) {
      browserStore.setState({ pendingChatScreenshot: null });
    }
  },
};

export function useBrowserStore<S = BrowserState>(
  selector?: (state: BrowserState) => S
): S {
  return useStore(browserStore, selector);
}

// ---------------------------------------------------------------------------
// Reactive Bus Event Subscription via activityStore
// ---------------------------------------------------------------------------

function isRecentEvent(evt: BusEvent): boolean {
  if (!evt.created_at) return true;
  const ts = Date.parse(evt.created_at);
  if (!Number.isFinite(ts)) return true;
  return Date.now() - ts <= LIVE_EVENT_MAX_AGE_MS;
}

function handleBusEvent(evt: BusEvent) {
  const topic = (evt.topic ?? "").trim().toLowerCase();
  const payload = (evt.payload ?? {}) as Record<string, unknown>;

  // 0. Explicit open-browser request (e.g. `jarvis_browser_open`)
  if (topic === "browser.open_requested") {
    const url = typeof payload.url === "string" ? payload.url : null;
    const showStage = payload.show_stage !== false;
    const embeddedStatus = payload.status as BrowserStatus | undefined;
    if (embeddedStatus && typeof embeddedStatus.running === "boolean") {
      applyBrowserStatus(embeddedStatus);
    }
    browserStore.setState((prev) => ({
      ...prev,
      isAgentBrowsing: false,
      activeDomain: extractDomain(url) ?? prev.activeDomain,
      pipDismissed: false,
    }));
    if (showStage) {
      browserActions.openStage({ navigateToChat: true });
    } else {
      updateStatusPolling();
      scheduleDebouncedStatusRefresh(350);
    }
    return;
  }

  // 1. Live agent browser action telemetry
  if (topic === "browser.action") {
    const tool = typeof payload.tool === "string" ? payload.tool : "";
    const url = typeof payload.url === "string" ? payload.url : null;
    const label =
      typeof payload.label === "string" && payload.label.trim()
        ? payload.label.trim()
        : humanizeBrowserTool(tool, url);
    const agentId =
      (typeof payload.agent_id === "string" && payload.agent_id) ||
      evt.agent_id ||
      "jarvis";
    const ts =
      typeof payload.timestamp_ms === "number" && Number.isFinite(payload.timestamp_ms)
        ? payload.timestamp_ms
        : Date.now();
    const domain = extractDomain(url);

    browserStore.setState((prev) => ({
      ...prev,
      isAgentBrowsing: prev.controlOwner === "human" ? false : true,
      activeDomain: domain ?? prev.activeDomain,
      liveActionLabel: label,
      liveActionAgent: agentId,
      liveActionUpdatedAt: ts,
      pipDismissed: false,
    }));

    scheduleBrowsingExpiry();
    updateStatusPolling();
    scheduleDebouncedStatusRefresh(900);

    const state = browserStore.getState();
    if (state.autoOpenOnAgentBrowse && !state.stageOpen) {
      browserActions.openStage();
    }
    return;
  }

  // 2. Control ownership / headed mode changed
  if (topic === "browser.control_changed") {
    const embeddedStatus = payload.status as BrowserStatus | undefined;
    if (embeddedStatus && typeof embeddedStatus.running === "boolean") {
      applyBrowserStatus(embeddedStatus);
      return;
    }

    const nextOwner =
      typeof payload.control_owner === "string"
        ? normalizeControlOwner(payload.control_owner)
        : undefined;
    const reason =
      typeof payload.handoff_reason === "string" ? payload.handoff_reason : null;
    const url = typeof payload.handoff_url === "string" ? payload.handoff_url : null;
    const agentId =
      typeof payload.handoff_agent_id === "string" ? payload.handoff_agent_id : null;
    const headed = typeof payload.headed === "boolean" ? payload.headed : undefined;

    browserStore.setState((prev) => {
      const owner = nextOwner ?? prev.controlOwner;
      return {
        ...prev,
        controlOwner: owner,
        isAgentBrowsing: owner === "human" ? false : prev.isAgentBrowsing,
        needsHumanControl: owner === "agent" ? false : prev.needsHumanControl,
        handoffReason: owner === "agent" ? null : reason ?? prev.handoffReason,
        handoffUrl: owner === "agent" ? null : url ?? prev.handoffUrl,
        handoffAgentId: owner === "agent" ? null : agentId ?? prev.handoffAgentId,
        activeDomain: extractDomain(url) ?? prev.activeDomain,
        status:
          prev.status && headed !== undefined
            ? { ...prev.status, headed, control_owner: owner }
            : prev.status,
      };
    });
    updateStatusPolling();
    scheduleDebouncedStatusRefresh(350);
    return;
  }

  // 3. Agent explicitly requested human handoff (SSO / MFA / CAPTCHA / passkey)
  if (topic === "browser.handoff_requested") {
    const reason =
      (typeof payload.reason === "string" && payload.reason.trim()) ||
      "Complete authentication or interactive step in the browser.";
    const url = typeof payload.url === "string" ? payload.url : null;
    const agentId =
      (typeof payload.agent_id === "string" && payload.agent_id) ||
      evt.agent_id ||
      null;
    const embeddedStatus = payload.status as BrowserStatus | undefined;

    if (embeddedStatus && typeof embeddedStatus.running === "boolean") {
      applyBrowserStatus(embeddedStatus);
    }

    browserStore.setState((prev) => ({
      ...prev,
      controlOwner: "human",
      needsHumanControl: true,
      handoffReason: reason,
      handoffUrl: url ?? prev.handoffUrl,
      handoffAgentId: agentId ?? prev.handoffAgentId,
      activeDomain: extractDomain(url) ?? prev.activeDomain,
      isAgentBrowsing: false,
      pipDismissed: false,
    }));

    emitToast({
      kind: "info",
      title: `Browser input needed: ${reason}`,
      detail: extractDomain(url) ?? undefined,
      durationMs: 8000,
    });

    // Respect Ambient Background: auto-open Stage on handoff when user is on Chat desktop;
    // when user is on another surface, keep PiP visible so they can 1-click "Take Control".
    const nav = navigationStore.getState();
    if (!nav.isMobile && nav.activeSurface === "chat" && !browserStore.getState().stageOpen) {
      browserActions.openStage();
    } else {
      updateStatusPolling();
      scheduleDebouncedStatusRefresh(350);
    }
    return;
  }

  // 4. Fallback telemetry from Playwright / browser_* tool events
  if (
    evt.kind === "tool_call_started" ||
    evt.kind === "tool_call_completed" ||
    topic.startsWith("tool.")
  ) {
    const toolName = String(
      payload.tool_name ?? payload.tool ?? payload.name ?? ""
    );
    if (!isBrowserToolName(toolName)) return;

    const toolArgs = (payload.tool_args ?? payload.arguments ?? null) as
      | Record<string, unknown>
      | null;
    const argUrl = typeof toolArgs?.url === "string" ? toolArgs.url : null;
    const domain = extractDomain(argUrl);

    if (evt.kind === "tool_call_started" || topic === "tool.started") {
      const now = Date.now();
      const cur = browserStore.getState();
      const hasVeryRecentRichAction =
        cur.liveActionLabel && now - cur.liveActionUpdatedAt < 600;
      const fallbackAction: BrowserActionSnapshot = {
        tool: toolName,
        label: hasVeryRecentRichAction
          ? cur.liveActionLabel!
          : humanizeBrowserTool(toolName, argUrl),
        url: argUrl,
        agent_id: evt.agent_id ?? "jarvis",
        timestamp_ms: now,
      };

      browserStore.setState((prev) => ({
        ...prev,
        isAgentBrowsing: prev.controlOwner === "human" ? false : true,
        activeDomain: domain ?? prev.activeDomain,
        liveActionLabel: fallbackAction.label,
        liveActionAgent: fallbackAction.agent_id ?? prev.liveActionAgent,
        liveActionUpdatedAt: now,
        pipDismissed: false,
      }));

      scheduleBrowsingExpiry();
      updateStatusPolling();
      scheduleDebouncedStatusRefresh(1000);

      const state = browserStore.getState();
      if (state.autoOpenOnAgentBrowse && !state.stageOpen) {
        browserActions.openStage();
      }
    } else {
      scheduleDebouncedStatusRefresh(800);
    }
  }
}

let subscriptionInitialized = false;

function initBrowserEventSubscription() {
  if (subscriptionInitialized || typeof window === "undefined") return;
  subscriptionInitialized = true;

  const seenIds = new Set<string>();
  let prevEvents = activityStore.getState().events;
  for (const e of prevEvents) {
    if (e.id) seenIds.add(e.id);
  }

  activityStore.subscribe(() => {
    const nextEvents = activityStore.getState().events;
    if (nextEvents === prevEvents) return;

    const newlyAdded: BusEvent[] = [];
    for (const evt of nextEvents) {
      if (!evt.id) continue;
      if (seenIds.has(evt.id)) break;
      newlyAdded.push(evt);
    }

    const isBulkHydrate = prevEvents.length === 0 && newlyAdded.length > 3;
    prevEvents = nextEvents;

    for (const evt of newlyAdded) {
      if (evt.id) seenIds.add(evt.id);
    }

    // Cap seenIds memory
    if (seenIds.size > 400) {
      const keep = new Set<string>();
      for (const e of nextEvents) {
        if (e.id) keep.add(e.id);
      }
      seenIds.clear();
      for (const id of keep) seenIds.add(id);
    }

    if (isBulkHydrate) return;

    // Process oldest-first among newly added live events
    for (let i = newlyAdded.length - 1; i >= 0; i -= 1) {
      const evt = newlyAdded[i];
      if (isRecentEvent(evt)) {
        handleBusEvent(evt);
      }
    }
  });

  // Light initial status sync once shell boots
  window.setTimeout(() => {
    void browserActions.refreshStatus();
  }, 700);
}

initBrowserEventSubscription();
