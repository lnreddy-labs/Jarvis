import type { BrowserControlOwner, BrowserTabInfo } from "../../types/jarvis";
import { getThreadRightPanelState, type NavigationState } from "../navigationStore";
import {
  cleanId,
  extractDomain,
  findHandoffForScope,
  getEffectiveHandoffs,
  normalizeIsolatedThreads,
  resolveTabOwnerThreadId,
} from "./helpers";
import type {
  BackgroundBrowserPiPState,
  BrowserState,
  BrowserViewControlState,
  ThreadBrowserView,
} from "./types";

export function selectThreadTabs(
  tabs: readonly BrowserTabInfo[],
  threadId: string | null | undefined
): BrowserTabInfo[] {
  const tid = cleanId(threadId);
  if (!tid) return [];
  return tabs.filter((t) => t.owner_thread_id === tid);
}

export function getEffectiveIsolatedThreads(browser: BrowserState): string[] {
  if (Array.isArray(browser.isolatedThreads) && browser.isolatedThreads.length > 0) {
    return browser.isolatedThreads;
  }
  if (Array.isArray(browser.status?.isolated_threads) && browser.status.isolated_threads.length > 0) {
    return normalizeIsolatedThreads(browser.status.isolated_threads);
  }
  return [];
}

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
  const threadTabs = selectThreadTabs(allTabs, tid);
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

  const isolatedThreads = getEffectiveIsolatedThreads(browser);
  const isThreadIsolated = Boolean(tid && isolatedThreads.includes(tid));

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
    isThreadIsolated,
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
    const domain =
      extractDomain(h.url) ??
      (targetTid ? browser.byThread[targetTid]?.activeDomain ?? null : browser.activeDomain);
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
