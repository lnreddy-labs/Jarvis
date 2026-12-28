import { jarvisClient } from "../lib/client";
import { emitToast } from "../lib/toast";
import type {
  BrowserActionSnapshot,
  BrowserControlOwner,
  BrowserHandoffState,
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
  /** Structured per-tab / per-thread active human handoffs */
  handoffs: BrowserHandoffState[];
  /** Per-tab control owner map (`tab_id -> "human"`) */
  tabControlOwners: Record<string, BrowserControlOwner>;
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
  handoffTabId: string | null;
  controlOwner: BrowserControlOwner;
  threadTabs: BrowserTabInfo[];
  threadTabCount: number;
  localSnapshots: ImageAttachment[];
}

export interface BrowserViewControlState {
  controlOwner: BrowserControlOwner;
  handoff: BrowserHandoffState | null;
  allHandoffs: BrowserHandoffState[];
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

function cleanId(raw?: string | null): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  return trimmed ? trimmed : null;
}

function makeHandoffScopeKey(threadId?: string | null, tabId?: string | null): string {
  const tab = cleanId(tabId);
  if (tab) return `tab:${tab}`;
  const tid = cleanId(threadId);
  if (tid) return `thread:${tid}`;
  return "global";
}

function resolveTabOwnerThreadId(tabs: BrowserTabInfo[], tabId: string): string | null {
  const tab = tabs.find((t) => t.id === tabId);
  return cleanId(tab?.owner_thread_id);
}

function handoffMatchesScope(
  h: BrowserHandoffState,
  tabs: BrowserTabInfo[],
  threadId?: string | null,
  tabId?: string | null
): boolean {
  const qThread = cleanId(threadId);
  const qTab = cleanId(tabId);
  const hTab = cleanId(h.tab_id);
  const hThread = cleanId(h.thread_id);

  // 1. Global handoff applies to every thread and tab
  if (!hTab && !hThread) return true;
  // 2. Unscoped query matches any active handoff
  if (!qThread && !qTab) return true;
  // 3. Both specify a tab: require exact tab match
  if (hTab && qTab) return hTab === qTab;
  // 4. Handoff is tab-scoped, query only specifies thread
  if (hTab) {
    const resolvedThread = hThread ?? resolveTabOwnerThreadId(tabs, hTab);
    return Boolean(qThread && resolvedThread === qThread);
  }
  // 5. Handoff is thread-scoped (no specific tab_id)
  if (hThread) {
    if (qThread === hThread) return true;
    if (qTab && resolveTabOwnerThreadId(tabs, qTab) === hThread) return true;
  }
  return false;
}

function getEffectiveHandoffs(browser: BrowserState): BrowserHandoffState[] {
  if (Array.isArray(browser.handoffs) && browser.handoffs.length > 0) {
    return browser.handoffs;
  }
  if (Array.isArray(browser.status?.handoffs) && browser.status.handoffs.length > 0) {
    return browser.status.handoffs;
  }
  // Legacy fallback for callers/tests that mutate flat controlOwner/handoff* fields directly
  if (browser.controlOwner === "human" || browser.needsHumanControl) {
    const tid = cleanId(browser.handoffThreadId);
    const tabId = cleanId(browser.handoffTabId);
    return [
      {
        scope_key: makeHandoffScopeKey(tid, tabId),
        tab_id: tabId,
        thread_id: tid,
        agent_id: cleanId(browser.handoffAgentId),
        reason: browser.handoffReason ?? null,
        url: browser.handoffUrl ?? null,
        started_at_ms: 0,
      },
    ];
  }
  return [];
}

function findHandoffForScope(
  handoffs: BrowserHandoffState[],
  tabs: BrowserTabInfo[],
  threadId?: string | null,
  tabId?: string | null
): BrowserHandoffState | null {
  const qTab = cleanId(tabId);
  if (qTab) {
    const exactTab = handoffs.find((h) => cleanId(h.tab_id) === qTab);
    if (exactTab) return exactTab;
  }
  return handoffs.find((h) => handoffMatchesScope(h, tabs, threadId, tabId)) ?? null;
}

function buildTabControlOwners(
  handoffs: BrowserHandoffState[],
  tabs: BrowserTabInfo[],
  explicitMap?: Record<string, BrowserControlOwner>
): Record<string, BrowserControlOwner> {
  const next: Record<string, BrowserControlOwner> = {};
  if (explicitMap) {
    for (const [k, v] of Object.entries(explicitMap)) {
      if (v === "human") next[k] = "human";
    }
  }
  for (const tab of tabs) {
    if (tab.control_owner === "human" || findHandoffForScope(handoffs, tabs, null, tab.id)) {
      next[tab.id] = "human";
    }
  }
  for (const h of handoffs) {
    const tabId = cleanId(h.tab_id);
    if (tabId) next[tabId] = "human";
  }
  return next;
}

function upsertHandoff(
  handoffs: BrowserHandoffState[],
  entry: BrowserHandoffState
): BrowserHandoffState[] {
  const filtered = handoffs.filter((h) => h.scope_key !== entry.scope_key);
  return [entry, ...filtered];
}

function removeMatchingHandoffs(
  handoffs: BrowserHandoffState[],
  tabs: BrowserTabInfo[],
  threadId?: string | null,
  tabId?: string | null
): BrowserHandoffState[] {
  const qThread = cleanId(threadId);
  const qTab = cleanId(tabId);
  if (!qThread && !qTab) return [];

  const next = handoffs.filter((h) => {
    const hTab = cleanId(h.tab_id);
    const hThread = cleanId(h.thread_id);
    if (qTab) {
      const exactTab = hTab === qTab;
      const threadWide =
        !hTab &&
        Boolean(hThread) &&
        ((Boolean(qThread) && hThread === qThread) ||
          resolveTabOwnerThreadId(tabs, qTab) === hThread);
      return !(exactTab || threadWide);
    }
    if (qThread) {
      const threadMatch = hThread === qThread;
      const ownedTabMatch = Boolean(hTab && resolveTabOwnerThreadId(tabs, hTab) === qThread);
      return !(threadMatch || ownedTabMatch);
    }
    return true;
  });

  // Fallback: if nothing scoped matched, clear a legacy global lock so user is never trapped
  if (next.length === handoffs.length) {
    return handoffs.filter((h) => Boolean(cleanId(h.tab_id) || cleanId(h.thread_id)));
  }
  return next;
}

function deriveSummaryFromHandoffs(
  handoffs: BrowserHandoffState[],
  tabs: BrowserTabInfo[],
  activeTargetId?: string | null,
  fallbackNeedsHuman = false
) {
  const primary =
    (activeTargetId ? findHandoffForScope(handoffs, tabs, null, activeTargetId) : null) ??
    handoffs[0] ??
    null;
  const controlOwner: BrowserControlOwner = handoffs.length > 0 ? "human" : "agent";
  const needsHumanControl =
    handoffs.length > 0
      ? handoffs.some((h) => Boolean(h.reason && h.reason.trim())) || fallbackNeedsHuman
      : false;
  return {
    controlOwner,
    needsHumanControl,
    handoffReason: primary?.reason ?? null,
    handoffUrl: primary?.url ?? null,
    handoffAgentId: primary?.agent_id ?? null,
    handoffThreadId: primary?.thread_id ?? null,
    handoffTabId: primary?.tab_id ?? null,
  };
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
  handoffs: [],
  tabControlOwners: {},
  lastActiveThreadId: null,
  byThread: {},
  controlBusy: false,
  popoutBusy: false,
  pendingChatScreenshot: null,
});

/**
 * Resolves the active human-control / handoff state for a specific viewed tab & thread
 * (used by `LiveBrowserPanel` so taking control or handing back one tab/thread never
 * masks another tab/thread's live browsing state).
 */
export function selectBrowserControlForView(
  browser: BrowserState,
  threadId?: string | null,
  tabId?: string | null
): BrowserViewControlState {
  const allTabs = browser.status?.tabs ?? [];
  const allHandoffs = getEffectiveHandoffs(browser);
  const handoff = findHandoffForScope(allHandoffs, allTabs, threadId, tabId);
  return {
    controlOwner: handoff ? "human" : "agent",
    handoff,
    allHandoffs,
  };
}

/**
 * Computes strictly thread-scoped browser UI state for a specific Chat thread.
 */
export function selectThreadBrowserView(
  browser: BrowserState,
  nav: Pick<NavigationState, "rightPanelByThread" | "rightPanelTab">,
  threadId: string | null | undefined
): ThreadBrowserView {
  const tid = cleanId(threadId);
  const panel = getThreadRightPanelState(nav, tid);
  const stageOpen = panel.open && panel.activeTab === "browser";
  const running = Boolean(browser.status?.running);
  const allTabs = browser.status?.tabs ?? [];
  const threadTabs = tid ? allTabs.filter((t) => t.owner_thread_id === tid) : [];
  const activity = tid ? browser.byThread[tid] : undefined;

  const allHandoffs = getEffectiveHandoffs(browser);
  const threadHandoff = findHandoffForScope(allHandoffs, allTabs, tid, null);
  const threadControlOwner: BrowserControlOwner = threadHandoff ? "human" : "agent";
  const isHandoffForThread = Boolean(
    threadHandoff &&
      (Boolean(threadHandoff.reason && threadHandoff.reason.trim()) ||
        (browser.needsHumanControl &&
          (!cleanId(threadHandoff.thread_id) || cleanId(threadHandoff.thread_id) === tid)))
  );

  const isBrowsingForThread = Boolean(
    threadControlOwner !== "human" && activity?.isAgentBrowsing
  );

  const threadTabDomain =
    extractDomain(
      threadTabs.find((t) => t.id === panel.browserTabId)?.url ?? threadTabs[0]?.url
    ) ?? null;

  const activeDomain =
    (isHandoffForThread ? extractDomain(threadHandoff?.url) : null) ??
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
    handoffReason: isHandoffForThread ? threadHandoff?.reason ?? null : null,
    handoffUrl: isHandoffForThread ? threadHandoff?.url ?? null : null,
    handoffAgentId: isHandoffForThread ? threadHandoff?.agent_id ?? null : null,
    handoffTabId: threadHandoff?.tab_id ?? null,
    controlOwner: threadControlOwner,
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

  const activeTid = cleanId(selectedThreadId);
  const onChat = nav.activeSurface === "chat";
  const activePanel = getThreadRightPanelState(nav, activeTid);
  const viewingBrowserOnChat = onChat && activePanel.open && activePanel.activeTab === "browser";
  const allTabs = browser.status?.tabs ?? [];
  const allHandoffs = getEffectiveHandoffs(browser);

  // Priority 1: Pending human handoff (SSO/MFA/CAPTCHA) in another thread or off Chat
  for (const h of allHandoffs) {
    const isUrgentHandoff = Boolean(
      (h.reason && h.reason.trim()) || browser.needsHumanControl
    );
    if (!isUrgentHandoff) continue;
    const targetTid =
      cleanId(h.thread_id) ??
      (cleanId(h.tab_id) ? resolveTabOwnerThreadId(allTabs, cleanId(h.tab_id)!) : null) ??
      browser.lastActiveThreadId ??
      null;
    const isSameThreadOnChat = onChat && Boolean(targetTid) && targetTid === activeTid;
    if (isSameThreadOnChat || (viewingBrowserOnChat && !targetTid)) {
      continue;
    }
    const domain = extractDomain(h.url) ?? (targetTid ? browser.byThread[targetTid]?.activeDomain ?? null : browser.activeDomain);
    const caption = h.reason || "Waiting for your input in the browser";
    const pipKey = `handoff:${targetTid ?? "global"}:${h.tab_id ?? ""}:${h.reason ?? ""}:${h.url ?? ""}`;
    const dismissed = browser.pipDismissed && browser.pipDismissedKey === pipKey;
    if (!dismissed) {
      return {
        visible: true,
        targetThreadId: targetTid,
        targetTabId:
          cleanId(h.tab_id) ??
          (targetTid ? browser.byThread[targetTid]?.lastTabId ?? null : null),
        isHandoff: true,
        activeDomain: domain,
        caption,
        agentId: cleanId(h.agent_id),
        pipKey,
      };
    }
  }

  // Priority 2: Active background browsing (excluding threads currently under human handoff)
  const browsingThreads = Object.values(browser.byThread)
    .filter(
      (t) =>
        t.isAgentBrowsing &&
        !findHandoffForScope(allHandoffs, allTabs, t.threadId, null)
    )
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
  const legacyControlOwner = normalizeControlOwner(status.control_owner);
  const lastAction = status.last_action ?? null;
  const now = Date.now();
  const actionAgeMs =
    lastAction && typeof lastAction.timestamp_ms === "number"
      ? now - lastAction.timestamp_ms
      : Number.POSITIVE_INFINITY;
  const actionThreadId = cleanId(lastAction?.thread_id);

  let nextHandoffs: BrowserHandoffState[];
  if (Array.isArray(status.handoffs)) {
    nextHandoffs = status.handoffs;
  } else if (legacyControlOwner === "human") {
    const tid = cleanId(status.handoff_thread_id);
    const tabId = cleanId(status.handoff_tab_id);
    nextHandoffs = [
      {
        scope_key: makeHandoffScopeKey(tid, tabId),
        tab_id: tabId,
        thread_id: tid,
        agent_id: cleanId(status.handoff_agent_id),
        reason: status.handoff_reason ?? null,
        url: status.handoff_url ?? null,
        started_at_ms: now,
      },
    ];
  } else {
    nextHandoffs = [];
  }

  const nextTabControlOwners = buildTabControlOwners(
    nextHandoffs,
    status.tabs,
    status.tab_control_owners
  );
  const actionBlockedByHuman = Boolean(
    findHandoffForScope(nextHandoffs, status.tabs, actionThreadId, null)
  );
  const hasFreshAction =
    status.running &&
    !actionBlockedByHuman &&
    actionAgeMs >= -5_000 &&
    actionAgeMs < AGENT_BROWSING_EXPIRE_MS;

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
        handoffs: [],
        tabControlOwners: {},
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

    // Clear active agent browsing ONLY on threads actually under human control
    for (const [tid, entry] of Object.entries(nextByThread)) {
      if (entry.isAgentBrowsing && findHandoffForScope(nextHandoffs, status.tabs, tid, null)) {
        nextByThread[tid] = { ...entry, isAgentBrowsing: false };
      }
    }

    if (hasFreshAction && actionThreadId) {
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

    const summary = deriveSummaryFromHandoffs(
      nextHandoffs,
      status.tabs,
      status.active_target_id,
      Boolean(status.handoff_reason || (nextHandoffs.length > 0 && prev.needsHumanControl))
    );
    const hasGlobalLock = nextHandoffs.some((h) => !cleanId(h.tab_id) && !cleanId(h.thread_id));
    const nextIsBrowsing = hasGlobalLock
      ? false
      : hasFreshAction
        ? true
        : hasAnyThreadBrowsing(nextByThread) ||
          (Object.keys(nextByThread).length === 0 &&
            prev.isAgentBrowsing &&
            now - prev.liveActionUpdatedAt < AGENT_BROWSING_EXPIRE_MS);

    return {
      ...prev,
      status,
      activeDomain: resolvedDomain,
      controlOwner: summary.controlOwner,
      needsHumanControl: summary.needsHumanControl,
      handoffReason: summary.handoffReason ?? (summary.controlOwner === "human" ? prev.handoffReason : null),
      handoffUrl: summary.handoffUrl ?? (summary.controlOwner === "human" ? prev.handoffUrl : null),
      handoffAgentId:
        summary.handoffAgentId ?? (summary.controlOwner === "human" ? prev.handoffAgentId : null),
      handoffThreadId:
        summary.handoffThreadId ?? (summary.controlOwner === "human" ? prev.handoffThreadId : null),
      handoffTabId:
        summary.handoffTabId ?? (summary.controlOwner === "human" ? prev.handoffTabId : null),
      handoffs: nextHandoffs,
      tabControlOwners: nextTabControlOwners,
      lastActiveThreadId:
        (summary.controlOwner === "human" ? summary.handoffThreadId : actionThreadId) ??
        actionThreadId ??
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
  const activeHandoffs = getEffectiveHandoffs(latest);
  const matchingCurrentHandoff = activeHandoffs.find((h) => {
    const isUrgent = Boolean((h.reason && h.reason.trim()) || latest.needsHumanControl);
    if (!isUrgent) return false;
    const hTid = cleanId(h.thread_id);
    return !hTid || !currentActiveThreadId || hTid === currentActiveThreadId;
  });

  if (!matchingCurrentHandoff) {
    if (activeHandoffs.length === 0) {
      lastAutoOpenedHandoffKey = null;
    }
  } else {
    const handoffTid = cleanId(matchingCurrentHandoff.thread_id);
    const handoffKey = `${handoffTid ?? ""}|${matchingCurrentHandoff.tab_id ?? ""}|${matchingCurrentHandoff.reason ?? ""}|${matchingCurrentHandoff.url ?? ""}`;
    if (
      handoffKey !== lastAutoOpenedHandoffKey &&
      !latest.stageOpen &&
      !nav.isMobile &&
      nav.activeSurface === "chat"
    ) {
      lastAutoOpenedHandoffKey = handoffKey;
      browserActions.openStage({
        threadId: handoffTid ?? currentActiveThreadId,
        tabId: cleanId(matchingCurrentHandoff.tab_id),
      });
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
      const hasEntry = threadId in prev.byThread;
      const hasHandoff = prev.handoffs.some((h) => cleanId(h.thread_id) === threadId);
      if (!hasEntry && !hasHandoff) return prev;
      const nextByThread = { ...prev.byThread };
      delete nextByThread[threadId];
      const tabs = prev.status?.tabs ?? [];
      const nextHandoffs = hasHandoff
        ? removeMatchingHandoffs(prev.handoffs, tabs, threadId, null)
        : prev.handoffs;
      const summary = deriveSummaryFromHandoffs(
        nextHandoffs,
        tabs,
        prev.status?.active_target_id
      );
      return {
        ...prev,
        ...summary,
        handoffs: nextHandoffs,
        tabControlOwners: buildTabControlOwners(nextHandoffs, tabs),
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
    opts?: { url?: string; threadId?: string; agentId?: string; tabId?: string }
  ): Promise<BrowserStatus | null> {
    const resolvedTid = resolveActiveThreadId(opts?.threadId);
    const panel = getThreadRightPanelState(navigationStore.getState(), resolvedTid);
    const resolvedTabId = cleanId(opts?.tabId) ?? cleanId(panel.browserTabId);
    browserStore.setState({ controlBusy: true });
    try {
      const s = await jarvisClient.browserTakeover({
        reason: reason?.trim() || undefined,
        url: opts?.url,
        thread_id: resolvedTid ?? undefined,
        agent_id: opts?.agentId,
        tab_id: resolvedTabId ?? undefined,
      });
      applyBrowserStatus(s);
      if (!Array.isArray(s.handoffs)) {
        // Fallback optimistic update for legacy servers that omit `handoffs`
        const entry: BrowserHandoffState = {
          scope_key: makeHandoffScopeKey(resolvedTid, resolvedTabId),
          tab_id: resolvedTabId,
          thread_id: resolvedTid,
          agent_id: cleanId(opts?.agentId),
          reason: reason?.trim() || null,
          url: opts?.url ?? null,
          started_at_ms: Date.now(),
        };
        browserStore.setState((prev) => {
          const tabs = prev.status?.tabs ?? [];
          const nextHandoffs = upsertHandoff(getEffectiveHandoffs(prev), entry);
          const nextByThread = { ...prev.byThread };
          if (resolvedTid && nextByThread[resolvedTid]?.isAgentBrowsing) {
            nextByThread[resolvedTid] = { ...nextByThread[resolvedTid], isAgentBrowsing: false };
          }
          const summary = deriveSummaryFromHandoffs(
            nextHandoffs,
            tabs,
            prev.status?.active_target_id
          );
          return {
            ...prev,
            ...summary,
            handoffs: nextHandoffs,
            tabControlOwners: buildTabControlOwners(nextHandoffs, tabs),
            byThread: nextByThread,
            isAgentBrowsing: hasAnyThreadBrowsing(nextByThread),
          };
        });
      }
      if (!panel.open || panel.activeTab !== "browser") {
        browserActions.openStage({ threadId: resolvedTid, tabId: resolvedTabId });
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

  async handBack(
    note?: string,
    opts?: { threadId?: string | null; tabId?: string | null }
  ): Promise<BrowserStatus | null> {
    browserStore.setState({ controlBusy: true });
    try {
      const trimmed = note?.trim();
      let targetThreadId: string | null = null;
      let targetTabId: string | null = null;

      if (opts && (opts.threadId !== undefined || opts.tabId !== undefined)) {
        targetThreadId = cleanId(opts.threadId);
        targetTabId = cleanId(opts.tabId);
      } else {
        // Default gracefully: if the currently active thread holds a handoff, release only that
        // thread/tab; otherwise omit targets so the backend clears any remaining lock.
        const cur = browserStore.getState();
        const activeTid = resolveActiveThreadId();
        const activePanel = getThreadRightPanelState(navigationStore.getState(), activeTid);
        const activeHandoff = activeTid
          ? findHandoffForScope(
              getEffectiveHandoffs(cur),
              cur.status?.tabs ?? [],
              activeTid,
              activePanel.browserTabId
            ) ??
            findHandoffForScope(getEffectiveHandoffs(cur), cur.status?.tabs ?? [], activeTid, null)
          : null;
        if (activeHandoff) {
          targetThreadId = cleanId(activeHandoff.thread_id) ?? activeTid;
          targetTabId = cleanId(activeHandoff.tab_id);
        }
      }

      const payload: { note?: string; thread_id?: string; tab_id?: string } = {};
      if (trimmed) payload.note = trimmed;
      if (targetThreadId) payload.thread_id = targetThreadId;
      if (targetTabId) payload.tab_id = targetTabId;

      const s = await jarvisClient.browserHandback(payload);
      applyBrowserStatus(s);
      if (!Array.isArray(s.handoffs)) {
        // Fallback cleanup for legacy servers that omit `handoffs`
        browserStore.setState((prev) => {
          const tabs = prev.status?.tabs ?? [];
          const nextHandoffs = removeMatchingHandoffs(
            getEffectiveHandoffs(prev),
            tabs,
            targetThreadId,
            targetTabId
          );
          const summary = deriveSummaryFromHandoffs(
            nextHandoffs,
            tabs,
            prev.status?.active_target_id
          );
          return {
            ...prev,
            ...summary,
            handoffs: nextHandoffs,
            tabControlOwners: buildTabControlOwners(nextHandoffs, tabs),
          };
        });
      }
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
    const evtTabId = cleanId(typeof payload.tab_id === "string" ? payload.tab_id : null);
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
      const tabs = prev.status?.tabs ?? [];
      const handoffs = getEffectiveHandoffs(prev);
      const blockedForScope = Boolean(
        findHandoffForScope(handoffs, tabs, evtThreadId, evtTabId)
      );
      const nextByThread = { ...prev.byThread };
      if (evtThreadId) {
        const existing = nextByThread[evtThreadId] ?? createEmptyThreadActivity(evtThreadId);
        nextByThread[evtThreadId] = {
          ...existing,
          isAgentBrowsing: blockedForScope ? false : true,
          activeDomain: domain ?? existing.activeDomain,
          liveActionLabel: label,
          liveActionAgent: agentId,
          liveActionUpdatedAt: ts,
          lastTabId: evtTabId ?? existing.lastTabId,
        };
      }
      return {
        ...prev,
        isAgentBrowsing: blockedForScope
          ? hasAnyThreadBrowsing(nextByThread)
          : true,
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

    const targetOwnerRaw =
      typeof payload.target_control_owner === "string"
        ? payload.target_control_owner
        : typeof payload.control_owner === "string"
          ? payload.control_owner
          : undefined;
    const nextOwner = targetOwnerRaw ? normalizeControlOwner(targetOwnerRaw) : undefined;
    const reason =
      typeof payload.handoff_reason === "string" ? payload.handoff_reason : null;
    const url = typeof payload.handoff_url === "string" ? payload.handoff_url : null;
    const agentId =
      typeof payload.handoff_agent_id === "string" ? payload.handoff_agent_id : null;
    const evtTabId = cleanId(
      typeof payload.tab_id === "string"
        ? payload.tab_id
        : typeof payload.handoff_tab_id === "string"
          ? payload.handoff_tab_id
          : null
    );
    const payloadHandoffs = Array.isArray(payload.handoffs)
      ? (payload.handoffs as BrowserHandoffState[])
      : null;
    const headed = typeof payload.headed === "boolean" ? payload.headed : undefined;

    browserStore.setState((prev) => {
      const tabs = prev.status?.tabs ?? [];
      let nextHandoffs = payloadHandoffs ?? getEffectiveHandoffs(prev);
      if (!payloadHandoffs) {
        if (nextOwner === "human") {
          nextHandoffs = upsertHandoff(nextHandoffs, {
            scope_key: makeHandoffScopeKey(evtThreadId, evtTabId),
            tab_id: evtTabId,
            thread_id: evtThreadId,
            agent_id: agentId,
            reason,
            url,
            started_at_ms: Date.now(),
          });
        } else if (nextOwner === "agent") {
          nextHandoffs = removeMatchingHandoffs(nextHandoffs, tabs, evtThreadId, evtTabId);
        }
      }

      const nextByThread = { ...prev.byThread };
      for (const [tid, entry] of Object.entries(nextByThread)) {
        if (entry.isAgentBrowsing && findHandoffForScope(nextHandoffs, tabs, tid, null)) {
          nextByThread[tid] = { ...entry, isAgentBrowsing: false };
        }
      }

      const summary = deriveSummaryFromHandoffs(
        nextHandoffs,
        tabs,
        prev.status?.active_target_id,
        nextHandoffs.length > 0 && prev.needsHumanControl
      );
      const nextTabControlOwners = buildTabControlOwners(nextHandoffs, tabs);

      return {
        ...prev,
        ...summary,
        handoffs: nextHandoffs,
        tabControlOwners: nextTabControlOwners,
        isAgentBrowsing: hasAnyThreadBrowsing(nextByThread),
        activeDomain: extractDomain(url) ?? prev.activeDomain,
        byThread: nextByThread,
        status:
          prev.status && headed !== undefined
            ? {
                ...prev.status,
                headed,
                control_owner: summary.controlOwner,
                handoffs: nextHandoffs,
                tab_control_owners: nextTabControlOwners,
              }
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
    const tabId = cleanId(typeof payload.tab_id === "string" ? payload.tab_id : null);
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
      const tabs = prev.status?.tabs ?? [];
      const handoffEntry: BrowserHandoffState = {
        scope_key: makeHandoffScopeKey(evtThreadId, tabId),
        tab_id: tabId,
        thread_id: evtThreadId,
        agent_id: agentId,
        reason,
        url,
        started_at_ms: Date.now(),
      };
      const nextHandoffs = upsertHandoff(getEffectiveHandoffs(prev), handoffEntry);
      const nextByThread = { ...prev.byThread };

      // Clear agent browsing ONLY for the thread requesting handoff (or all threads if global)
      if (!evtThreadId && !tabId) {
        for (const [tid, entry] of Object.entries(nextByThread)) {
          if (entry.isAgentBrowsing) {
            nextByThread[tid] = { ...entry, isAgentBrowsing: false };
          }
        }
      } else if (evtThreadId) {
        const existing = nextByThread[evtThreadId] ?? createEmptyThreadActivity(evtThreadId);
        nextByThread[evtThreadId] = {
          ...existing,
          isAgentBrowsing: false,
          activeDomain: domain ?? existing.activeDomain,
          lastTabId: tabId ?? existing.lastTabId,
        };
      }

      const summary = deriveSummaryFromHandoffs(
        nextHandoffs,
        tabs,
        prev.status?.active_target_id,
        true
      );
      const nextTabControlOwners = buildTabControlOwners(nextHandoffs, tabs);

      return {
        ...prev,
        ...summary,
        handoffs: nextHandoffs,
        tabControlOwners: nextTabControlOwners,
        lastActiveThreadId: evtThreadId ?? prev.lastActiveThreadId,
        activeDomain: domain ?? prev.activeDomain,
        isAgentBrowsing: hasAnyThreadBrowsing(nextByThread),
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
    const argTabId = cleanId(
      typeof toolArgs?.tab_id === "string"
        ? toolArgs.tab_id
        : typeof toolArgs?.target_id === "string"
          ? toolArgs.target_id
          : null
    );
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
        const tabs = prev.status?.tabs ?? [];
        const handoffs = getEffectiveHandoffs(prev);
        const blockedForScope = Boolean(
          findHandoffForScope(handoffs, tabs, evtThreadId, argTabId)
        );
        const nextByThread = { ...prev.byThread };
        if (evtThreadId) {
          const existing = nextByThread[evtThreadId] ?? createEmptyThreadActivity(evtThreadId);
          nextByThread[evtThreadId] = {
            ...existing,
            isAgentBrowsing: blockedForScope ? false : true,
            activeDomain: domain ?? existing.activeDomain,
            liveActionLabel: fallbackAction.label,
            liveActionAgent: fallbackAction.agent_id ?? existing.liveActionAgent,
            liveActionUpdatedAt: now,
            lastTabId: argTabId ?? existing.lastTabId,
          };
        }
        return {
          ...prev,
          isAgentBrowsing: blockedForScope
            ? hasAnyThreadBrowsing(nextByThread)
            : true,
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
