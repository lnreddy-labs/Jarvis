import { jarvisClient } from "../lib/client";
import { emitToast } from "../lib/toast";
import type {
  BrowserActionSnapshot,
  BrowserControlOwner,
  BrowserStatus,
  BrowserTabInfo,
  BusEvent,
  ImageAttachment,
} from "../types/jarvis";
import { activityStore } from "./activityStore";
import { createStore, useStore } from "./createStore";
import {
  clampRightPanelWidth,
  getThreadRightPanelState,
  getWidthForRightPanelTab,
  navigationActions,
  navigationStore,
  resolveActiveThreadId,
  type NavigationState,
} from "./navigationStore";

const AUTO_OPEN_STORAGE_KEY = "jarvis.browserStage.autoOpen";
const AGENT_BROWSING_EXPIRE_MS = 20_000;
const STATUS_SYNC_INTERVAL_MS = 4_000;
const LIVE_EVENT_MAX_AGE_MS = 15_000;
const MAX_LOCAL_SNAPSHOTS_PER_THREAD = 20;

export interface PendingChatScreenshot {
  id: string;
  threadId: string | null;
  attachment: ImageAttachment;
  prompt?: string;
}

export interface ThreadBrowserActivity {
  threadId: string;
  isAgentBrowsing: boolean;
  activeDomain: string | null;
  liveActionLabel: string | null;
  liveActionAgent: string | null;
  liveActionUpdatedAt: number;
  lastTabId: string | null;
  localSnapshots: ImageAttachment[];
}

export interface BrowserState {
  /** Mirror of whether the currently active thread has the Browser tab open */
  stageOpen: boolean;
  /** Mirror of saved browser width */
  stageWidth: number;
  /** Mirror of whether the currently active thread has the Browser tab maximized */
  stageMaximized: boolean;
  autoOpenOnAgentBrowse: boolean;
  pipDismissed: boolean;
  pipDismissedKey: string | null;
  status: BrowserStatus | null;
  /** Global convenience flags (kept for backward compatibility) */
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
  handoffThreadId: string | null;
  handoffTabId: string | null;
  lastActiveThreadId: string | null;
  byThread: Record<string, ThreadBrowserActivity>;
  controlBusy: boolean;
  popoutBusy: boolean;
  pendingChatScreenshot: PendingChatScreenshot | null;
}

export interface ThreadBrowserView {
  threadId: string | null;
  stageOpen: boolean;
  running: boolean;
  isAgentBrowsing: boolean;
  activeDomain: string | null;
  liveActionLabel: string | null;
  liveActionAgent: string | null;
  needsHumanControl: boolean;
  handoffReason: string | null;
  handoffUrl: string | null;
  handoffAgentId: string | null;
  controlOwner: BrowserControlOwner;
  threadTabs: BrowserTabInfo[];
  threadTabCount: number;
  localSnapshots: ImageAttachment[];
}

export interface BackgroundBrowserPiPState {
  visible: boolean;
  targetThreadId: string | null;
  targetTabId: string | null;
  isHandoff: boolean;
  activeDomain: string | null;
  caption: string;
  agentId: string | null;
  pipKey: string;
}

export function clampBrowserStageWidth(width: number): number {
  const nav = navigationStore.getState();
  return clampRightPanelWidth(width, {
    tab: "browser",
    sidebarOpen: nav.sidebarOpen,
  });
}

function readInitialAutoOpen(): boolean {
  if (typeof window === "undefined") return false;
  try {
    return window.localStorage.getItem(AUTO_OPEN_STORAGE_KEY) === "true";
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
    lower === "jarvis_browser_request_handoff" ||
    lower === "jarvis_browser_open" ||
    lower === "jarvis_browser_screenshot"
  );
}

function humanizeBrowserTool(toolName?: string | null, url?: string | null): string {
  const lower = (toolName ?? "").trim().toLowerCase();
  const domain = extractDomain(url);
  if (lower.includes("navigate") || lower.includes("goto") || lower === "jarvis_browser_open") {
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

function createEmptyThreadActivity(threadId: string): ThreadBrowserActivity {
  return {
    threadId,
    isAgentBrowsing: false,
    activeDomain: null,
    liveActionLabel: null,
    liveActionAgent: null,
    liveActionUpdatedAt: 0,
    lastTabId: null,
    localSnapshots: [],
  };
}

function computeMirrorFromNav(nav: NavigationState, activeThreadId?: string | null) {
  const tid = resolveActiveThreadId(activeThreadId);
  const panel = getThreadRightPanelState(nav, tid);
  const stageOpen = panel.open && panel.activeTab === "browser";
  return {
    stageOpen,
    stageWidth: getWidthForRightPanelTab(nav, "browser"),
    stageMaximized: stageOpen && panel.maximized,
  };
}

const initialMirror = computeMirrorFromNav(navigationStore.getState());

export const browserStore = createStore<BrowserState>({
  stageOpen: initialMirror.stageOpen,
  stageWidth: initialMirror.stageWidth,
  stageMaximized: initialMirror.stageMaximized,
  autoOpenOnAgentBrowse: readInitialAutoOpen(),
  pipDismissed: false,
  pipDismissedKey: null,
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
  handoffThreadId: null,
  handoffTabId: null,
  lastActiveThreadId: null,
  byThread: {},
  controlBusy: false,
  popoutBusy: false,
  pendingChatScreenshot: null,
});

/**
 * Computes strictly thread-scoped browser UI state for a specific Chat thread.
 */
export function selectThreadBrowserView(
  browser: BrowserState,
  nav: Pick<NavigationState, "rightPanelByThread" | "rightPanelTab">,
  threadId: string | null | undefined
): ThreadBrowserView {
  const tid = threadId && threadId.trim() ? threadId.trim() : null;
  const panel = getThreadRightPanelState(nav, tid);
  const stageOpen = panel.open && panel.activeTab === "browser";
  const running = Boolean(browser.status?.running);
  const allTabs = browser.status?.tabs ?? [];
  const threadTabs = tid ? allTabs.filter((t) => t.owner_thread_id === tid) : [];
  const activity = tid ? browser.byThread[tid] : undefined;

  const isHandoffForThread =
    browser.needsHumanControl &&
    (tid
      ? browser.handoffThreadId === tid ||
        (!browser.handoffThreadId && browser.lastActiveThreadId === tid)
      : !browser.handoffThreadId);

  const isBrowsingForThread = Boolean(
    browser.controlOwner !== "human" && activity?.isAgentBrowsing
  );

  const threadTabDomain =
    extractDomain(
      threadTabs.find((t) => t.id === panel.browserTabId)?.url ?? threadTabs[0]?.url
    ) ?? null;

  const activeDomain =
    (isHandoffForThread ? extractDomain(browser.handoffUrl) : null) ??
    activity?.activeDomain ??
    threadTabDomain ??
    null;

  return {
    threadId: tid,
    stageOpen,
    running,
    isAgentBrowsing: isBrowsingForThread,
    activeDomain,
    liveActionLabel: isBrowsingForThread ? activity?.liveActionLabel ?? null : null,
    liveActionAgent: isBrowsingForThread ? activity?.liveActionAgent ?? null : null,
    needsHumanControl: isHandoffForThread,
    handoffReason: isHandoffForThread ? browser.handoffReason : null,
    handoffUrl: isHandoffForThread ? browser.handoffUrl : null,
    handoffAgentId: isHandoffForThread ? browser.handoffAgentId : null,
    controlOwner: browser.controlOwner,
    threadTabs,
    threadTabCount: threadTabs.length,
    localSnapshots: activity?.localSnapshots ?? [],
  };
}

/**
 * Selects the highest-priority background browser session that should surface
 * in the floating `BrowserPiP` card:
 *  - Shows when the user is on a non-Chat surface (Home, Missions, Settings, etc.), OR
 *  - Shows on Chat when a *different* thread is actively browsing or requesting handoff.
 */
export function selectBackgroundBrowserPiP(
  browser: BrowserState,
  nav: Pick<NavigationState, "activeSurface" | "rightPanelByThread" | "rightPanelTab">,
  selectedThreadId: string | null | undefined
): BackgroundBrowserPiPState {
  const empty: BackgroundBrowserPiPState = {
    visible: false,
    targetThreadId: null,
    targetTabId: null,
    isHandoff: false,
    activeDomain: null,
    caption: "",
    agentId: null,
    pipKey: "",
  };

  const activeTid = selectedThreadId && selectedThreadId.trim() ? selectedThreadId.trim() : null;
  const onChat = nav.activeSurface === "chat";
  const activePanel = getThreadRightPanelState(nav, activeTid);
  const viewingBrowserOnChat = onChat && activePanel.open && activePanel.activeTab === "browser";

  // Priority 1: Pending human handoff (SSO/MFA/CAPTCHA)
  if (browser.needsHumanControl) {
    const targetTid = browser.handoffThreadId ?? browser.lastActiveThreadId ?? null;
    const isSameThreadOnChat = onChat && Boolean(targetTid) && targetTid === activeTid;
    // If the user is already on the requesting thread on Chat, ThreadHeader + Composer dock
    // handle it (and desktop auto-opens the Browser tab). Show PiP only away from that thread/surface.
    if (!isSameThreadOnChat && !(viewingBrowserOnChat && !targetTid)) {
      const domain = extractDomain(browser.handoffUrl) ?? browser.activeDomain;
      const caption =
        browser.handoffReason || "Waiting for your input in the browser";
      const pipKey = `handoff:${targetTid ?? "global"}:${browser.handoffReason ?? ""}:${browser.handoffUrl ?? ""}`;
      const dismissed = browser.pipDismissed && browser.pipDismissedKey === pipKey;
      if (!dismissed) {
        return {
          visible: true,
          targetThreadId: targetTid,
          targetTabId: browser.handoffTabId ?? (targetTid ? browser.byThread[targetTid]?.lastTabId ?? null : null),
          isHandoff: true,
          activeDomain: domain,
          caption,
          agentId: browser.handoffAgentId,
          pipKey,
        };
      }
    }
  }

  // Priority 2: Active background browsing
  const browsingThreads = Object.values(browser.byThread)
    .filter((t) => t.isAgentBrowsing)
    .sort((a, b) => b.liveActionUpdatedAt - a.liveActionUpdatedAt);

  for (const item of browsingThreads) {
    const isSameThreadOnChat = onChat && item.threadId === activeTid;
    if (isSameThreadOnChat) {
      // Same thread already displays live pill in ThreadHeader or live stage in RightPanel
      continue;
    }
    const pipKey = `live:${item.threadId}`;
    const dismissed = browser.pipDismissed && browser.pipDismissedKey === pipKey;
    if (dismissed) continue;
    return {
      visible: true,
      targetThreadId: item.threadId,
      targetTabId: item.lastTabId,
      isHandoff: false,
      activeDomain: item.activeDomain,
      caption: item.liveActionLabel || `${item.liveActionAgent || "Jarvis"} is browsing…`,
      agentId: item.liveActionAgent,
      pipKey,
    };
  }

  // Fallback for legacy/unattributed browsing away from Chat
  if (!onChat && browser.isAgentBrowsing) {
    const pipKey = `live:${browser.lastActiveThreadId ?? "global"}`;
    const dismissed = browser.pipDismissed && browser.pipDismissedKey === pipKey;
    if (!dismissed) {
      return {
        visible: true,
        targetThreadId: browser.lastActiveThreadId,
        targetTabId: null,
        isHandoff: false,
        activeDomain: browser.activeDomain,
        caption: browser.liveActionLabel || `${browser.liveActionAgent || "Jarvis"} is browsing…`,
        agentId: browser.liveActionAgent,
        pipKey,
      };
    }
  }

  return empty;
}

let browsingExpireTimer: number | undefined;
let debouncedRefreshTimer: number | undefined;
let statusPollTimer: number | undefined;
let refreshInFlight = false;
let lastAutoOpenedHandoffKey: string | null = null;

function hasAnyThreadBrowsing(byThread: Record<string, ThreadBrowserActivity>): boolean {
  return Object.values(byThread).some((entry) => entry.isAgentBrowsing);
}

function scheduleBrowsingExpiry(delayMs = AGENT_BROWSING_EXPIRE_MS) {
  if (typeof window === "undefined") return;
  if (browsingExpireTimer !== undefined) {
    window.clearTimeout(browsingExpireTimer);
  }
  browsingExpireTimer = window.setTimeout(() => {
    browsingExpireTimer = undefined;
    const now = Date.now();
    const cur = browserStore.getState();
    let changed = false;
    let nextSoonestRemaining = Number.POSITIVE_INFINITY;
    const nextByThread: Record<string, ThreadBrowserActivity> = { ...cur.byThread };

    for (const [tid, entry] of Object.entries(cur.byThread)) {
      if (!entry.isAgentBrowsing) continue;
      const age = now - entry.liveActionUpdatedAt;
      if (age >= AGENT_BROWSING_EXPIRE_MS - 250) {
        nextByThread[tid] = { ...entry, isAgentBrowsing: false };
        changed = true;
      } else {
        nextSoonestRemaining = Math.min(nextSoonestRemaining, AGENT_BROWSING_EXPIRE_MS - age);
      }
    }

    const globalStillFresh =
      cur.isAgentBrowsing && now - cur.liveActionUpdatedAt < AGENT_BROWSING_EXPIRE_MS - 250;
    const anyThreadBrowsing = hasAnyThreadBrowsing(nextByThread);
    const nextGlobalBrowsing = anyThreadBrowsing || (Object.keys(nextByThread).length === 0 && globalStillFresh);

    if (changed || nextGlobalBrowsing !== cur.isAgentBrowsing) {
      browserStore.setState({
        byThread: nextByThread,
        isAgentBrowsing: nextGlobalBrowsing,
      });
      updateStatusPolling();
    }

    if (Number.isFinite(nextSoonestRemaining)) {
      scheduleBrowsingExpiry(Math.max(500, nextSoonestRemaining));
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
  const nav = navigationStore.getState();
  const activePanelOpenBrowser = nav.activeSurface === "chat" && s.stageOpen;
  const shouldPoll =
    activePanelOpenBrowser ||
    s.isAgentBrowsing ||
    hasAnyThreadBrowsing(s.byThread) ||
    s.needsHumanControl;
  if (shouldPoll && statusPollTimer === undefined) {
    statusPollTimer = window.setInterval(() => {
      void browserActions.refreshStatus();
    }, STATUS_SYNC_INTERVAL_MS);
  } else if (!shouldPoll && statusPollTimer !== undefined) {
    window.clearInterval(statusPollTimer);
    statusPollTimer = undefined;
  }
}

function syncMirrorsFromNavigation() {
  const nav = navigationStore.getState();
  const mirror = computeMirrorFromNav(nav);
  const cur = browserStore.getState();
  if (
    cur.stageOpen !== mirror.stageOpen ||
    cur.stageWidth !== mirror.stageWidth ||
    cur.stageMaximized !== mirror.stageMaximized
  ) {
    browserStore.setState(mirror);
    updateStatusPolling();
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
    status.running &&
    controlOwner === "agent" &&
    actionAgeMs >= -5_000 &&
    actionAgeMs < AGENT_BROWSING_EXPIRE_MS;

  const statusHandoffThreadId = status.handoff_thread_id ?? null;
  const actionThreadId = lastAction?.thread_id ?? null;

  browserStore.setState((prev) => {
    const resolvedDomain =
      extractDomain(status.handoff_url) ??
      extractDomain(activeTab?.url) ??
      extractDomain(lastAction?.url) ??
      (status.running ? prev.activeDomain : null);

    if (!status.running) {
      const clearedByThread: Record<string, ThreadBrowserActivity> = {};
      for (const [tid, entry] of Object.entries(prev.byThread)) {
        clearedByThread[tid] = {
          ...entry,
          isAgentBrowsing: false,
          liveActionLabel: null,
          liveActionAgent: null,
        };
      }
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
        handoffThreadId: null,
        handoffTabId: null,
        byThread: clearedByThread,
      };
    }

    const nextByThread: Record<string, ThreadBrowserActivity> = { ...prev.byThread };

    // Sync tab domains per owning thread
    for (const tab of status.tabs) {
      if (!tab.owner_thread_id) continue;
      const tid = tab.owner_thread_id;
      const existing = nextByThread[tid] ?? createEmptyThreadActivity(tid);
      const tabDomain = extractDomain(tab.url);
      if (tab.id === status.active_target_id || !existing.lastTabId) {
        nextByThread[tid] = {
          ...existing,
          lastTabId: tab.id,
          activeDomain: tabDomain ?? existing.activeDomain,
        };
      }
    }

    // If human has control, clear active agent browsing across all threads
    if (controlOwner === "human") {
      for (const [tid, entry] of Object.entries(nextByThread)) {
        if (entry.isAgentBrowsing) {
          nextByThread[tid] = { ...entry, isAgentBrowsing: false };
        }
      }
    } else if (hasFreshAction && actionThreadId) {
      const existing = nextByThread[actionThreadId] ?? createEmptyThreadActivity(actionThreadId);
      nextByThread[actionThreadId] = {
        ...existing,
        isAgentBrowsing: true,
        activeDomain: extractDomain(lastAction?.url) ?? existing.activeDomain,
        liveActionLabel: lastAction?.label || existing.liveActionLabel,
        liveActionAgent: lastAction?.agent_id || existing.liveActionAgent,
        liveActionUpdatedAt: Math.max(
          existing.liveActionUpdatedAt,
          lastAction?.timestamp_ms ?? now
        ),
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
          : hasAnyThreadBrowsing(nextByThread) ||
            (prev.isAgentBrowsing && now - prev.liveActionUpdatedAt < AGENT_BROWSING_EXPIRE_MS);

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
      handoffThreadId:
        controlOwner === "human" ? (statusHandoffThreadId ?? prev.handoffThreadId) : null,
      handoffTabId: controlOwner === "human" ? prev.handoffTabId : null,
      lastActiveThreadId:
        (controlOwner === "human" ? statusHandoffThreadId : actionThreadId) ??
        prev.lastActiveThreadId,
      isAgentBrowsing: nextIsBrowsing,
      liveActionLabel:
        hasFreshAction && lastAction?.label ? lastAction.label : prev.liveActionLabel,
      liveActionAgent:
        hasFreshAction && lastAction?.agent_id ? lastAction.agent_id : prev.liveActionAgent,
      liveActionUpdatedAt:
        hasFreshAction && lastAction?.timestamp_ms
          ? Math.max(prev.liveActionUpdatedAt, lastAction.timestamp_ms)
          : prev.liveActionUpdatedAt,
      byThread: nextByThread,
    };
  });

  if (hasFreshAction) {
    scheduleBrowsingExpiry(Math.max(1_000, AGENT_BROWSING_EXPIRE_MS - Math.max(0, actionAgeMs)));
  }

  const latest = browserStore.getState();
  const nav = navigationStore.getState();
  const currentActiveThreadId = resolveActiveThreadId();
  if (!latest.needsHumanControl) {
    lastAutoOpenedHandoffKey = null;
  } else {
    const handoffTid = latest.handoffThreadId;
    const handoffKey = `${handoffTid ?? ""}|${latest.handoffReason ?? ""}|${latest.handoffUrl ?? ""}`;
    const isForCurrentThread =
      !handoffTid || !currentActiveThreadId || handoffTid === currentActiveThreadId;
    if (
      handoffKey !== lastAutoOpenedHandoffKey &&
      isForCurrentThread &&
      !latest.stageOpen &&
      !nav.isMobile &&
      nav.activeSurface === "chat"
    ) {
      lastAutoOpenedHandoffKey = handoffKey;
      browserActions.openStage({ threadId: handoffTid ?? currentActiveThreadId });
      return;
    }
  }
  updateStatusPolling();
}

export const browserActions = {
  openStage(opts?: {
    navigateToChat?: boolean;
    threadId?: string | null;
    tabId?: string | null;
  }) {
    const tid = resolveActiveThreadId(opts?.threadId);
    navigationActions.openThreadRightPanel(tid, "browser", {
      navigateToChat: opts?.navigateToChat,
      browserTabId: opts?.tabId,
      fromUser: true,
    });
    browserStore.setState({
      pipDismissed: false,
      pipDismissedKey: null,
    });
    syncMirrorsFromNavigation();
    updateStatusPolling();
    void browserActions.refreshStatus();
  },

  closeStage(threadId?: string | null) {
    const tid = resolveActiveThreadId(threadId);
    const panel = getThreadRightPanelState(navigationStore.getState(), tid);
    if (panel.open && panel.activeTab === "browser") {
      navigationActions.closeThreadRightPanel(tid);
    }
    syncMirrorsFromNavigation();
    updateStatusPolling();
  },

  toggleStage(threadId?: string | null) {
    const tid = resolveActiveThreadId(threadId);
    const panel = getThreadRightPanelState(navigationStore.getState(), tid);
    if (panel.open && panel.activeTab === "browser") {
      browserActions.closeStage(tid);
    } else {
      browserActions.openStage({ threadId: tid });
    }
  },

  setStageWidth(width: number, persist = false) {
    navigationActions.setRightPanelWidthForTab("browser", width, persist);
    syncMirrorsFromNavigation();
  },

  toggleStageMaximized(threadId?: string | null) {
    const tid = resolveActiveThreadId(threadId);
    navigationActions.toggleThreadRightPanelMaximized(tid, "browser");
    syncMirrorsFromNavigation();
    updateStatusPolling();
    void browserActions.refreshStatus();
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

  dismissPiP(pipKey?: string) {
    browserStore.setState({
      pipDismissed: true,
      pipDismissedKey: pipKey ?? null,
    });
  },

  addLocalSnapshot(threadId: string | null | undefined, snap: ImageAttachment) {
    const tid = resolveActiveThreadId(threadId);
    if (!tid) return;
    browserStore.setState((prev) => {
      const existing = prev.byThread[tid] ?? createEmptyThreadActivity(tid);
      return {
        ...prev,
        byThread: {
          ...prev.byThread,
          [tid]: {
            ...existing,
            localSnapshots: [snap, ...existing.localSnapshots].slice(
              0,
              MAX_LOCAL_SNAPSHOTS_PER_THREAD
            ),
          },
        },
      };
    });
  },

  clearLocalSnapshots(threadId: string | null | undefined) {
    const tid = resolveActiveThreadId(threadId);
    if (!tid) return;
    browserStore.setState((prev) => {
      const existing = prev.byThread[tid];
      if (!existing || existing.localSnapshots.length === 0) return prev;
      return {
        ...prev,
        byThread: {
          ...prev.byThread,
          [tid]: {
            ...existing,
            localSnapshots: [],
          },
        },
      };
    });
  },

  pruneThreadBrowser(threadId: string) {
    if (!threadId) return;
    browserStore.setState((prev) => {
      if (!(threadId in prev.byThread)) return prev;
      const nextByThread = { ...prev.byThread };
      delete nextByThread[threadId];
      return {
        ...prev,
        byThread: nextByThread,
        lastActiveThreadId:
          prev.lastActiveThreadId === threadId ? null : prev.lastActiveThreadId,
      };
    });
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
    const resolvedTid = resolveActiveThreadId(opts?.threadId);
    browserStore.setState({ controlBusy: true });
    try {
      const s = await jarvisClient.browserTakeover({
        reason: reason?.trim() || undefined,
        url: opts?.url,
        thread_id: resolvedTid ?? undefined,
        agent_id: opts?.agentId,
      });
      applyBrowserStatus(s);
      browserStore.setState((prev) => ({
        ...prev,
        controlOwner: "human",
        isAgentBrowsing: false,
        handoffReason: reason?.trim() || prev.handoffReason,
        handoffThreadId: resolvedTid ?? prev.handoffThreadId,
      }));
      const panel = getThreadRightPanelState(navigationStore.getState(), resolvedTid);
      if (!panel.open || panel.activeTab !== "browser") {
        browserActions.openStage({ threadId: resolvedTid });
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
        handoffThreadId: null,
        handoffTabId: null,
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

  stageScreenshotForChat(
    attachment: ImageAttachment,
    prompt?: string,
    threadId?: string | null
  ) {
    const resolvedTid = resolveActiveThreadId(threadId);
    const id = `snap_chat_${Date.now()}_${Math.random().toString(36).slice(2, 6)}`;
    browserStore.setState({
      pendingChatScreenshot: {
        id,
        threadId: resolvedTid,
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
// Reactive Bus Event Subscription via activityStore + Navigation Mirror Sync
// ---------------------------------------------------------------------------

function isRecentEvent(evt: BusEvent): boolean {
  if (!evt.created_at) return true;
  const ts = Date.parse(evt.created_at);
  if (!Number.isFinite(ts)) return true;
  return Date.now() - ts <= LIVE_EVENT_MAX_AGE_MS;
}

function extractEventThreadId(evt: BusEvent, payload: Record<string, unknown>): string | null {
  const fromPayload = typeof payload.thread_id === "string" ? payload.thread_id.trim() : "";
  if (fromPayload) return fromPayload;
  const fromHandoff =
    typeof payload.handoff_thread_id === "string" ? payload.handoff_thread_id.trim() : "";
  if (fromHandoff) return fromHandoff;
  const fromEvt = typeof evt.thread_id === "string" ? evt.thread_id.trim() : "";
  if (fromEvt) return fromEvt;
  return null;
}

export function handleBrowserBusEvent(evt: BusEvent) {
  const topic = (evt.topic ?? "").trim().toLowerCase();
  const payload = (evt.payload ?? {}) as Record<string, unknown>;
  const evtThreadId = extractEventThreadId(evt, payload);
  const activeThreadId = resolveActiveThreadId();
  const isCurrentThread = !evtThreadId || !activeThreadId || evtThreadId === activeThreadId;

  // 0. Explicit open-browser request (e.g. `jarvis_browser_open`)
  if (topic === "browser.open_requested") {
    const url = typeof payload.url === "string" ? payload.url : null;
    const tabId = typeof payload.tab_id === "string" ? payload.tab_id : null;
    const showStage = payload.show_stage !== false;
    const embeddedStatus = payload.status as BrowserStatus | undefined;
    if (embeddedStatus && typeof embeddedStatus.running === "boolean") {
      applyBrowserStatus(embeddedStatus);
    }
    const domain = extractDomain(url);
    browserStore.setState((prev) => {
      const nextByThread = { ...prev.byThread };
      if (evtThreadId) {
        const existing = nextByThread[evtThreadId] ?? createEmptyThreadActivity(evtThreadId);
        nextByThread[evtThreadId] = {
          ...existing,
          activeDomain: domain ?? existing.activeDomain,
          lastTabId: tabId ?? existing.lastTabId,
        };
      }
      return {
        ...prev,
        activeDomain: domain ?? prev.activeDomain,
        lastActiveThreadId: evtThreadId ?? prev.lastActiveThreadId,
        byThread: nextByThread,
        pipDismissed: false,
        pipDismissedKey: null,
      };
    });

    const targetTid = evtThreadId ?? activeThreadId;
    if (showStage && targetTid) {
      const nav = navigationStore.getState();
      if (isCurrentThread && nav.activeSurface === "chat") {
        // Active thread on Chat: open Browser tab beside the conversation
        browserActions.openStage({ threadId: targetTid, tabId });
      } else {
        // Background thread or user is on another surface:
        // remember Browser state on the owning thread WITHOUT hijacking the current screen!
        navigationActions.patchThreadRightPanelState(targetTid, {
          open: true,
          activeTab: "browser",
          browserTabId: tabId ?? undefined,
        });
        emitToast({
          kind: "info",
          title: domain ? `Browser opened ${domain}` : "Browser opened in background thread",
          detail: "Switch to that thread to view its Live Browser.",
          durationMs: 4500,
        });
        updateStatusPolling();
        scheduleDebouncedStatusRefresh(350);
      }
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

    browserStore.setState((prev) => {
      const nextByThread = { ...prev.byThread };
      if (evtThreadId) {
        const existing = nextByThread[evtThreadId] ?? createEmptyThreadActivity(evtThreadId);
        nextByThread[evtThreadId] = {
          ...existing,
          isAgentBrowsing: prev.controlOwner === "human" ? false : true,
          activeDomain: domain ?? existing.activeDomain,
          liveActionLabel: label,
          liveActionAgent: agentId,
          liveActionUpdatedAt: ts,
        };
      }
      return {
        ...prev,
        isAgentBrowsing: prev.controlOwner === "human" ? false : true,
        activeDomain: domain ?? prev.activeDomain,
        liveActionLabel: label,
        liveActionAgent: agentId,
        liveActionUpdatedAt: ts,
        lastActiveThreadId: evtThreadId ?? prev.lastActiveThreadId,
        byThread: nextByThread,
      };
    });

    scheduleBrowsingExpiry();
    updateStatusPolling();
    scheduleDebouncedStatusRefresh(900);

    const state = browserStore.getState();
    const nav = navigationStore.getState();
    if (state.autoOpenOnAgentBrowse) {
      const targetTid = evtThreadId ?? activeThreadId;
      if (targetTid) {
        const targetPanel = getThreadRightPanelState(nav, targetTid);
        if (!targetPanel.open) {
          if (isCurrentThread && nav.activeSurface === "chat") {
            browserActions.openStage({ threadId: targetTid });
          } else {
            navigationActions.patchThreadRightPanelState(targetTid, {
              open: true,
              activeTab: "browser",
            });
          }
        }
      }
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
      const nextByThread = { ...prev.byThread };
      if (owner === "human") {
        for (const [tid, entry] of Object.entries(nextByThread)) {
          if (entry.isAgentBrowsing) {
            nextByThread[tid] = { ...entry, isAgentBrowsing: false };
          }
        }
      }
      return {
        ...prev,
        controlOwner: owner,
        isAgentBrowsing: owner === "human" ? false : prev.isAgentBrowsing,
        needsHumanControl: owner === "agent" ? false : prev.needsHumanControl,
        handoffReason: owner === "agent" ? null : reason ?? prev.handoffReason,
        handoffUrl: owner === "agent" ? null : url ?? prev.handoffUrl,
        handoffAgentId: owner === "agent" ? null : agentId ?? prev.handoffAgentId,
        handoffThreadId: owner === "agent" ? null : evtThreadId ?? prev.handoffThreadId,
        handoffTabId: owner === "agent" ? null : prev.handoffTabId,
        activeDomain: extractDomain(url) ?? prev.activeDomain,
        byThread: nextByThread,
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
    const tabId = typeof payload.tab_id === "string" ? payload.tab_id : null;
    const agentId =
      (typeof payload.agent_id === "string" && payload.agent_id) ||
      evt.agent_id ||
      null;
    const embeddedStatus = payload.status as BrowserStatus | undefined;

    if (embeddedStatus && typeof embeddedStatus.running === "boolean") {
      applyBrowserStatus(embeddedStatus);
    }

    const domain = extractDomain(url);
    browserStore.setState((prev) => {
      const nextByThread = { ...prev.byThread };
      for (const [tid, entry] of Object.entries(nextByThread)) {
        if (entry.isAgentBrowsing) {
          nextByThread[tid] = { ...entry, isAgentBrowsing: false };
        }
      }
      if (evtThreadId) {
        const existing = nextByThread[evtThreadId] ?? createEmptyThreadActivity(evtThreadId);
        nextByThread[evtThreadId] = {
          ...existing,
          isAgentBrowsing: false,
          activeDomain: domain ?? existing.activeDomain,
          lastTabId: tabId ?? existing.lastTabId,
        };
      }
      return {
        ...prev,
        controlOwner: "human",
        needsHumanControl: true,
        handoffReason: reason,
        handoffUrl: url ?? prev.handoffUrl,
        handoffAgentId: agentId ?? prev.handoffAgentId,
        handoffThreadId: evtThreadId ?? prev.handoffThreadId,
        handoffTabId: tabId ?? prev.handoffTabId,
        lastActiveThreadId: evtThreadId ?? prev.lastActiveThreadId,
        activeDomain: domain ?? prev.activeDomain,
        isAgentBrowsing: false,
        byThread: nextByThread,
        pipDismissed: false,
        pipDismissedKey: null,
      };
    });

    emitToast({
      kind: "info",
      title: `Browser input needed: ${reason}`,
      detail: domain ?? undefined,
      durationMs: 8000,
    });

    const nav = navigationStore.getState();
    const targetTid = evtThreadId ?? activeThreadId;
    if (!nav.isMobile && nav.activeSurface === "chat" && isCurrentThread) {
      browserActions.openStage({ threadId: targetTid, tabId });
    } else {
      if (targetTid) {
        navigationActions.patchThreadRightPanelState(targetTid, {
          open: true,
          activeTab: "browser",
          browserTabId: tabId ?? undefined,
        });
      }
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

    const toolArgs = (payload.tool_args ?? payload.arguments ?? payload.args ?? null) as
      | Record<string, unknown>
      | null;
    const argUrl = typeof toolArgs?.url === "string" ? toolArgs.url : null;
    const domain = extractDomain(argUrl);

    if (evt.kind === "tool_call_started" || topic === "tool.started") {
      const now = Date.now();
      const cur = browserStore.getState();
      const prevThreadAct = evtThreadId ? cur.byThread[evtThreadId] : undefined;
      const hasVeryRecentRichAction =
        (prevThreadAct?.liveActionLabel && now - prevThreadAct.liveActionUpdatedAt < 600) ||
        (!evtThreadId && cur.liveActionLabel && now - cur.liveActionUpdatedAt < 600);
      const fallbackAction: BrowserActionSnapshot = {
        tool: toolName,
        label: hasVeryRecentRichAction
          ? (prevThreadAct?.liveActionLabel ?? cur.liveActionLabel!)
          : humanizeBrowserTool(toolName, argUrl),
        url: argUrl,
        agent_id: evt.agent_id ?? "jarvis",
        thread_id: evtThreadId,
        timestamp_ms: now,
      };

      browserStore.setState((prev) => {
        const nextByThread = { ...prev.byThread };
        if (evtThreadId) {
          const existing = nextByThread[evtThreadId] ?? createEmptyThreadActivity(evtThreadId);
          nextByThread[evtThreadId] = {
            ...existing,
            isAgentBrowsing: prev.controlOwner === "human" ? false : true,
            activeDomain: domain ?? existing.activeDomain,
            liveActionLabel: fallbackAction.label,
            liveActionAgent: fallbackAction.agent_id ?? existing.liveActionAgent,
            liveActionUpdatedAt: now,
          };
        }
        return {
          ...prev,
          isAgentBrowsing: prev.controlOwner === "human" ? false : true,
          activeDomain: domain ?? prev.activeDomain,
          liveActionLabel: fallbackAction.label,
          liveActionAgent: fallbackAction.agent_id ?? prev.liveActionAgent,
          liveActionUpdatedAt: now,
          lastActiveThreadId: evtThreadId ?? prev.lastActiveThreadId,
          byThread: nextByThread,
        };
      });

      scheduleBrowsingExpiry();
      updateStatusPolling();
      scheduleDebouncedStatusRefresh(1000);

      const state = browserStore.getState();
      const nav = navigationStore.getState();
      if (state.autoOpenOnAgentBrowse) {
        const targetTid = evtThreadId ?? activeThreadId;
        if (targetTid) {
          const targetPanel = getThreadRightPanelState(nav, targetTid);
          if (!targetPanel.open) {
            if (isCurrentThread && nav.activeSurface === "chat") {
              browserActions.openStage({ threadId: targetTid });
            } else {
              navigationActions.patchThreadRightPanelState(targetTid, {
                open: true,
                activeTab: "browser",
              });
            }
          }
        }
      }
    } else {
      scheduleDebouncedStatusRefresh(800);
    }
  }
}

// Keep browserStore stage mirrors synchronized with navigationStore (one-way!)
// Runs unconditionally so SSR/Node environments also stay in sync.
navigationStore.subscribe(() => {
  syncMirrorsFromNavigation();
});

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
        handleBrowserBusEvent(evt);
      }
    }
  });

  // Light initial status sync once shell boots
  window.setTimeout(() => {
    void browserActions.refreshStatus();
  }, 700);
}

initBrowserEventSubscription();
