import type {
  BrowserControlOwner,
  BrowserHandoffState,
  BrowserTabInfo,
  BusEvent,
} from "../../types/jarvis";
import type { BrowserState, ThreadBrowserActivity } from "./types";

export const AUTO_OPEN_STORAGE_KEY = "jarvis.browserStage.autoOpen";
export const AGENT_BROWSING_EXPIRE_MS = 20_000;
export const STATUS_SYNC_INTERVAL_MS = 4_000;
export const LIVE_EVENT_MAX_AGE_MS = 15_000;
export const MAX_LOCAL_SNAPSHOTS_PER_THREAD = 20;

export function readInitialAutoOpen(): boolean {
  if (typeof window === "undefined") return false;
  try {
    return window.localStorage.getItem(AUTO_OPEN_STORAGE_KEY) === "true";
  } catch {
    return false;
  }
}

export function writeAutoOpen(value: boolean): void {
  if (typeof window === "undefined") return;
  try {
    window.localStorage.setItem(AUTO_OPEN_STORAGE_KEY, value ? "true" : "false");
  } catch {
    // ignore storage errors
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

export function isBrowserToolName(toolName: string): boolean {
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

export function humanizeBrowserTool(toolName?: string | null, url?: string | null): string {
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

export function normalizeControlOwner(raw?: string | null): BrowserControlOwner {
  return raw === "human" ? "human" : "agent";
}

export function cleanId(raw?: string | null): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  return trimmed ? trimmed : null;
}

export function normalizeIsolatedThreads(raw?: readonly string[] | null): string[] {
  if (!Array.isArray(raw) || raw.length === 0) return [];
  const unique = new Set<string>();
  for (const item of raw) {
    const cleaned = cleanId(item);
    if (cleaned) unique.add(cleaned);
  }
  return Array.from(unique).sort();
}

export function toggleIsolatedThreadList(
  current: readonly string[],
  threadId: string,
  isolated: boolean
): string[] {
  const set = new Set(normalizeIsolatedThreads(current));
  if (isolated) {
    set.add(threadId);
  } else {
    set.delete(threadId);
  }
  return Array.from(set).sort();
}

export function makeHandoffScopeKey(threadId?: string | null, tabId?: string | null): string {
  const tab = cleanId(tabId);
  if (tab) return `tab:${tab}`;
  const tid = cleanId(threadId);
  if (tid) return `thread:${tid}`;
  return "global";
}

export function resolveTabOwnerThreadId(tabs: BrowserTabInfo[], tabId: string): string | null {
  const tab = tabs.find((t) => t.id === tabId);
  return cleanId(tab?.owner_thread_id);
}

export function handoffMatchesScope(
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

export function getEffectiveHandoffs(browser: BrowserState): BrowserHandoffState[] {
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

export function findHandoffForScope(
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

export function buildTabControlOwners(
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

export function upsertHandoff(
  handoffs: BrowserHandoffState[],
  entry: BrowserHandoffState
): BrowserHandoffState[] {
  const filtered = handoffs.filter((h) => h.scope_key !== entry.scope_key);
  return [entry, ...filtered];
}

export function removeMatchingHandoffs(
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

export function deriveSummaryFromHandoffs(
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

export function createEmptyThreadActivity(threadId: string): ThreadBrowserActivity {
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

export function hasAnyThreadBrowsing(byThread: Record<string, ThreadBrowserActivity>): boolean {
  return Object.values(byThread).some((entry) => entry.isAgentBrowsing);
}

export function isRecentEvent(evt: BusEvent): boolean {
  if (!evt.created_at) return true;
  const ts = Date.parse(evt.created_at);
  if (!Number.isFinite(ts)) return true;
  return Date.now() - ts <= LIVE_EVENT_MAX_AGE_MS;
}

export function extractEventThreadId(evt: BusEvent, payload: Record<string, unknown>): string | null {
  const fromPayload = typeof payload.thread_id === "string" ? payload.thread_id.trim() : "";
  if (fromPayload) return fromPayload;
  const fromHandoff =
    typeof payload.handoff_thread_id === "string" ? payload.handoff_thread_id.trim() : "";
  if (fromHandoff) return fromHandoff;
  const fromEvt = typeof evt.thread_id === "string" ? evt.thread_id.trim() : "";
  if (fromEvt) return fromEvt;
  return null;
}
