import { jarvisClient } from "../lib/client";
import { emitToast } from "../lib/toast";
import type {
  BrowserHandoffState,
  BrowserStatus,
  ImageAttachment,
} from "../types/jarvis";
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
import {
  createBrowserBusEventHandler,
  initBrowserEventSubscription,
} from "./browser/events";
import {
  AGENT_BROWSING_EXPIRE_MS,
  MAX_LOCAL_SNAPSHOTS_PER_THREAD,
  STATUS_SYNC_INTERVAL_MS,
  buildTabControlOwners,
  cleanId,
  createEmptyThreadActivity,
  deriveSummaryFromHandoffs,
  extractDomain,
  findHandoffForScope,
  getEffectiveHandoffs,
  hasAnyThreadBrowsing,
  makeHandoffScopeKey,
  readInitialAutoOpen,
  removeMatchingHandoffs,
  toggleIsolatedThreadList,
  upsertHandoff,
  writeAutoOpen,
} from "./browser/helpers";
import {
  selectBackgroundBrowserPiP,
  selectBrowserControlForView,
  selectThreadBrowserView,
} from "./browser/selectors";
import { reduceBrowserStatus } from "./browser/statusReducer";
import type {
  BackgroundBrowserPiPState,
  BrowserState,
  BrowserViewControlState,
  PendingChatScreenshot,
  ThreadBrowserActivity,
  ThreadBrowserView,
} from "./browser/types";

export type {
  BackgroundBrowserPiPState,
  BrowserState,
  BrowserViewControlState,
  PendingChatScreenshot,
  ThreadBrowserActivity,
  ThreadBrowserView,
};
export {
  extractDomain,
  selectBackgroundBrowserPiP,
  selectBrowserControlForView,
  selectThreadBrowserView,
};

export function clampBrowserStageWidth(width: number): number {
  const nav = navigationStore.getState();
  return clampRightPanelWidth(width, {
    tab: "browser",
    sidebarOpen: nav.sidebarOpen,
  });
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
  isolatedThreads: [],
  lastActiveThreadId: null,
  byThread: {},
  controlBusy: false,
  popoutBusy: false,
  isolationBusy: false,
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
    const nextGlobalBrowsing =
      anyThreadBrowsing || (Object.keys(nextByThread).length === 0 && globalStillFresh);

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
  let reducedFreshAction = false;
  let reducedActionAgeMs = Number.POSITIVE_INFINITY;
  browserStore.setState((prev) => {
    const res = reduceBrowserStatus(prev, status);
    reducedFreshAction = res.hasFreshAction;
    reducedActionAgeMs = res.actionAgeMs;
    return res.nextState;
  });

  if (reducedFreshAction) {
    scheduleBrowsingExpiry(
      Math.max(1_000, AGENT_BROWSING_EXPIRE_MS - Math.max(0, reducedActionAgeMs))
    );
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
    writeAutoOpen(value);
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
      const hasIsolated = prev.isolatedThreads.includes(threadId);
      if (!hasEntry && !hasHandoff && !hasIsolated) return prev;
      const nextByThread = { ...prev.byThread };
      delete nextByThread[threadId];
      const tabs = prev.status?.tabs ?? [];
      const nextHandoffs = hasHandoff
        ? removeMatchingHandoffs(prev.handoffs, tabs, threadId, null)
        : prev.handoffs;
      const nextIsolated = hasIsolated
        ? prev.isolatedThreads.filter((id) => id !== threadId)
        : prev.isolatedThreads;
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
        isolatedThreads: nextIsolated,
        status:
          hasIsolated && prev.status
            ? { ...prev.status, isolated_threads: nextIsolated }
            : prev.status,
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

  async setThreadIsolation(
    threadId: string,
    isolated: boolean
  ): Promise<BrowserStatus | null> {
    const tid = cleanId(threadId);
    if (!tid) return null;

    const snapshotPrev = browserStore.getState();
    const prevIsolated = snapshotPrev.isolatedThreads;
    const prevStatus = snapshotPrev.status;
    const optimisticIsolated = toggleIsolatedThreadList(prevIsolated, tid, isolated);

    browserStore.setState((prev) => ({
      ...prev,
      isolationBusy: true,
      isolatedThreads: optimisticIsolated,
      status: prev.status
        ? { ...prev.status, isolated_threads: optimisticIsolated }
        : prev.status,
    }));

    try {
      const res = await jarvisClient.setBrowserThreadIsolation(tid, isolated);
      if (res?.status) {
        applyBrowserStatus(res.status);
        if (!Array.isArray(res.status.isolated_threads)) {
          browserStore.setState((prev) => ({
            ...prev,
            isolatedThreads: toggleIsolatedThreadList(prev.isolatedThreads, tid, res.isolated),
          }));
        }
      }
      emitToast({
        kind: "ok",
        title: isolated ? "Isolated browser session enabled" : "Shared browser session enabled",
        detail: isolated
          ? "New tabs in this thread use a separate cookie & storage jar."
          : "New tabs in this thread share the default browser profile.",
      });
      return res?.status ?? browserStore.getState().status;
    } catch (err) {
      browserStore.setState((prev) => ({
        ...prev,
        isolatedThreads: prevIsolated,
        status: prevStatus,
      }));
      emitToast({
        kind: "err",
        title: "Could not update browser session isolation",
        detail: err instanceof Error ? err.message : String(err),
      });
      return null;
    } finally {
      browserStore.setState({ isolationBusy: false });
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

export const handleBrowserBusEvent = createBrowserBusEventHandler({
  store: browserStore,
  applyBrowserStatus,
  openStage: (opts) => browserActions.openStage(opts),
  scheduleBrowsingExpiry,
  scheduleDebouncedStatusRefresh,
  updateStatusPolling,
});

// Keep browserStore stage mirrors synchronized with navigationStore (one-way!)
// Runs unconditionally so SSR/Node environments also stay in sync.
navigationStore.subscribe(() => {
  syncMirrorsFromNavigation();
});

initBrowserEventSubscription(handleBrowserBusEvent, () => browserActions.refreshStatus());
