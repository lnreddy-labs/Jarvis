import { useCallback, useEffect, useMemo, useRef } from "react";
import { jarvisClient } from "../../lib/client";
import { emitToast } from "../../lib/toast";
import {
  browserActions,
  selectBrowserControlForView,
  type BrowserState,
  type ThreadBrowserView,
} from "../../state/browserStore";
import type {
  BrowserDevToolsDrawerTab,
  BrowserTabScope,
  ThreadRecord,
} from "../../types/jarvis";
import type { BrowserWsState, ConsoleEntry, InspectedElement, NetworkEntry } from "./types";
import { formatAgentName, normalizeUrl } from "./utils";

export interface UseBrowserTabsOptions {
  browser: BrowserState;
  threadView: ThreadBrowserView;
  threadId: string | null;
  threadTitle: string | null;
  threads: ThreadRecord[];
  preferredTabId: string | null;
  onActiveTabChange?: (tabId: string | null) => void;
  tabScope: BrowserTabScope;
  activeTabId: string | null;
  setActiveTabId: React.Dispatch<React.SetStateAction<string | null>>;
  urlInput: string;
  setUrlInput: React.Dispatch<React.SetStateAction<string>>;
  urlFocused: boolean;
  setUrlFocused: React.Dispatch<React.SetStateAction<boolean>>;
  setEmptyUrlInput: React.Dispatch<React.SetStateAction<string>>;
  starting: boolean;
  setStarting: React.Dispatch<React.SetStateAction<boolean>>;
  setError: React.Dispatch<React.SetStateAction<string | null>>;
  setFrameSrc: React.Dispatch<React.SetStateAction<string | null>>;
  setWsState: React.Dispatch<React.SetStateAction<BrowserWsState>>;
  setPickMode: React.Dispatch<React.SetStateAction<boolean>>;
  setHoverElement: React.Dispatch<React.SetStateAction<InspectedElement | null>>;
  setPickedElement: React.Dispatch<React.SetStateAction<InspectedElement | null>>;
  setElementNote: React.Dispatch<React.SetStateAction<string>>;
  setHandoffNote: React.Dispatch<React.SetStateAction<string>>;
  setShowDrivingPrompt: React.Dispatch<React.SetStateAction<boolean>>;
  setMenuOpen: React.Dispatch<React.SetStateAction<boolean>>;
  setDrawerTab: (
    next:
      | BrowserDevToolsDrawerTab
      | ((prev: BrowserDevToolsDrawerTab) => BrowserDevToolsDrawerTab)
  ) => void;
  setConsoleLogs: React.Dispatch<React.SetStateAction<ConsoleEntry[]>>;
  setNetworkEntries: React.Dispatch<React.SetStateAction<NetworkEntry[]>>;
  activeTabUrlRef: React.MutableRefObject<string>;
  viewportRef: React.RefObject<HTMLDivElement>;
  refreshStatus: () => Promise<void>;
  sendWs: (payload: Record<string, unknown>) => void;
  closeWs: () => void;
}

export function useBrowserTabs(opts: UseBrowserTabsOptions) {
  const {
    browser,
    threadView,
    threadId,
    threadTitle,
    threads,
    preferredTabId,
    onActiveTabChange,
    tabScope,
    activeTabId,
    setActiveTabId,
    urlInput,
    setUrlInput,
    urlFocused,
    setUrlFocused,
    setEmptyUrlInput,
    starting,
    setStarting,
    setError,
    setFrameSrc,
    setWsState,
    setPickMode,
    setHoverElement,
    setPickedElement,
    setElementNote,
    setHandoffNote,
    setShowDrivingPrompt,
    setMenuOpen,
    setDrawerTab,
    setConsoleLogs,
    setNetworkEntries,
    activeTabUrlRef,
    viewportRef,
    refreshStatus,
    sendWs,
    closeWs,
  } = opts;

  const status = browser.status;
  const isThreadIsolated = threadView.isThreadIsolated;

  const lastManualTabSwitchAtRef = useRef<number>(0);
  const lastServerTargetIdRef = useRef<string | null>(null);
  const onActiveTabChangeRef = useRef(onActiveTabChange);
  onActiveTabChangeRef.current = onActiveTabChange;

  const selectAndRememberTab = useCallback(
    (nextId: string | null) => {
      setActiveTabId(nextId);
      onActiveTabChangeRef.current?.(nextId);
    },
    [setActiveTabId]
  );

  const threadTitleById = useMemo(() => {
    const map = new Map<string, string>();
    for (const t of threads) {
      map.set(t.id, t.title || "Untitled thread");
    }
    return map;
  }, [threads]);

  const activeTab = status?.tabs.find((t) => t.id === activeTabId) ?? null;

  // Determine whether an agent or human is actively controlling the currently viewed tab/thread
  const activeTabOwnerThreadId = activeTab?.owner_thread_id ?? null;
  const effectiveControlThreadId = activeTabOwnerThreadId ?? threadId;
  const viewControl = useMemo(
    () => selectBrowserControlForView(browser, effectiveControlThreadId, activeTabId),
    [browser, effectiveControlThreadId, activeTabId]
  );
  const activeViewHandoff = viewControl.handoff;
  const isHumanInControl = Boolean(status?.running && viewControl.controlOwner === "human");

  const activeTabOwnerActivity = activeTabOwnerThreadId
    ? browser.byThread[activeTabOwnerThreadId]
    : undefined;
  const isAgentBrowsingCurrentView = Boolean(
    !isHumanInControl &&
      (activeTabOwnerThreadId && activeTabOwnerThreadId !== threadId
        ? activeTabOwnerActivity?.isAgentBrowsing
        : threadView.isAgentBrowsing || activeTabOwnerActivity?.isAgentBrowsing)
  );
  const liveActionLabel =
    activeTabOwnerThreadId && activeTabOwnerThreadId !== threadId
      ? activeTabOwnerActivity?.isAgentBrowsing
        ? activeTabOwnerActivity.liveActionLabel
        : null
      : threadView.isAgentBrowsing
        ? threadView.liveActionLabel
        : activeTabOwnerActivity?.isAgentBrowsing
          ? activeTabOwnerActivity.liveActionLabel
          : null;
  const liveActionAgent =
    activeTabOwnerThreadId && activeTabOwnerThreadId !== threadId
      ? activeTabOwnerActivity?.isAgentBrowsing
        ? activeTabOwnerActivity.liveActionAgent
        : null
      : threadView.isAgentBrowsing
        ? threadView.liveActionAgent
        : activeTabOwnerActivity?.isAgentBrowsing
          ? activeTabOwnerActivity.liveActionAgent
          : null;
  const drivingThreadId =
    activeTabOwnerThreadId && activeTabOwnerThreadId !== threadId
      ? activeTabOwnerActivity?.isAgentBrowsing
        ? activeTabOwnerThreadId
        : null
      : threadView.isAgentBrowsing
        ? threadId
        : activeTabOwnerActivity?.isAgentBrowsing
          ? activeTabOwnerThreadId
          : null;

  const isAgentActivelyDriving = Boolean(
    status?.running && !isHumanInControl && isAgentBrowsingCurrentView
  );
  const handoffOwnerThreadId = activeViewHandoff?.thread_id ?? null;
  const handoffReason = activeViewHandoff?.reason ?? null;
  const isOtherThreadTab = Boolean(
    threadId && activeTabOwnerThreadId && activeTabOwnerThreadId !== threadId
  );
  const otherThreadTitle =
    isOtherThreadTab && activeTabOwnerThreadId
      ? threadTitleById.get(activeTabOwnerThreadId) || "another thread"
      : null;
  const isOtherThreadHandoff = Boolean(
    isHumanInControl &&
      threadId &&
      handoffOwnerThreadId &&
      handoffOwnerThreadId !== threadId
  );
  const handoffThreadTitle = handoffOwnerThreadId
    ? threadTitleById.get(handoffOwnerThreadId) || "another thread"
    : null;

  const activeDriverName = formatAgentName(liveActionAgent);
  const hudLabel = liveActionLabel?.trim() || "Browsing…";
  const drivingOtherThreadTitle =
    drivingThreadId && threadId && drivingThreadId !== threadId
      ? threadTitleById.get(drivingThreadId) || "Another thread"
      : null;

  // Reset transient per-thread state & focus this thread's tab when switching threads
  const prevThreadIdRef = useRef<string | null>(threadId);
  useEffect(() => {
    if (prevThreadIdRef.current === threadId) return;
    prevThreadIdRef.current = threadId;
    setError(null);
    setHoverElement(null);
    setPickedElement(null);
    setElementNote("");
    setHandoffNote("");
    setShowDrivingPrompt(false);
    setPickMode(false);
    setConsoleLogs([]);
    setNetworkEntries([]);
    setFrameSrc(null);
    setUrlFocused(false);

    if (!status?.running || status.tabs.length === 0) {
      setActiveTabId(null);
      setUrlInput("");
      return;
    }

    const preferredValid =
      preferredTabId && status.tabs.some((t) => t.id === preferredTabId)
        ? preferredTabId
        : null;
    const ownedTab = threadId
      ? status.tabs.find((t) => t.owner_thread_id === threadId) ?? null
      : null;
    const nextId =
      preferredValid ?? ownedTab?.id ?? status.active_target_id ?? status.tabs[0]?.id ?? null;

    setActiveTabId(nextId);
    if (nextId) {
      onActiveTabChangeRef.current?.(nextId);
      const nextTab = status.tabs.find((t) => t.id === nextId);
      setUrlInput(nextTab?.url && nextTab.url !== "about:blank" ? nextTab.url : "");
      if (ownedTab && nextId === ownedTab.id && status.active_target_id !== nextId) {
        lastManualTabSwitchAtRef.current = Date.now();
        lastServerTargetIdRef.current = nextId;
        void jarvisClient
          .activateBrowserTab(nextId)
          .then((s) => browserActions.setStatus(s))
          .catch(() => {});
      }
    } else {
      setUrlInput("");
    }
  }, [
    threadId,
    preferredTabId,
    status,
    setActiveTabId,
    setConsoleLogs,
    setElementNote,
    setError,
    setFrameSrc,
    setHandoffNote,
    setHoverElement,
    setNetworkEntries,
    setPickMode,
    setPickedElement,
    setShowDrivingPrompt,
    setUrlFocused,
    setUrlInput,
  ]);

  // Synchronize activeTabId whenever browserStore.status updates
  useEffect(() => {
    if (!status || !status.running || status.tabs.length === 0) {
      setActiveTabId(null);
      return;
    }
    const serverTarget = status.active_target_id ?? null;
    const prevServerTarget = lastServerTargetIdRef.current;
    lastServerTargetIdRef.current = serverTarget;
    const recentlySwitchedManually = Date.now() - lastManualTabSwitchAtRef.current < 3500;

    setActiveTabId((prev) => {
      const serverTab = serverTarget
        ? status.tabs.find((t) => t.id === serverTarget) ?? null
        : null;
      const serverTargetValid = Boolean(serverTab);
      const serverBelongsToCurrentThread =
        !threadId ||
        !serverTab?.owner_thread_id ||
        serverTab.owner_thread_id === threadId;

      if (
        serverTargetValid &&
        serverTarget &&
        serverBelongsToCurrentThread &&
        serverTarget !== prev &&
        serverTarget !== prevServerTarget &&
        !recentlySwitchedManually
      ) {
        onActiveTabChangeRef.current?.(serverTarget);
        return serverTarget;
      }

      if (prev && status.tabs.some((t) => t.id === prev)) return prev;

      const preferredValid =
        preferredTabId && status.tabs.some((t) => t.id === preferredTabId)
          ? preferredTabId
          : null;
      const ownedTab = threadId
        ? status.tabs.find((t) => t.owner_thread_id === threadId)?.id ?? null
        : null;
      const fallback =
        preferredValid ??
        ownedTab ??
        (serverTargetValid ? serverTarget : null) ??
        status.tabs[0]?.id ??
        null;
      onActiveTabChangeRef.current?.(fallback);
      return fallback;
    });
  }, [status, threadId, preferredTabId, setActiveTabId]);

  useEffect(() => {
    activeTabUrlRef.current = activeTab?.url || "";
    if (!urlFocused) {
      setUrlInput(activeTab?.url && activeTab.url !== "about:blank" ? activeTab.url : "");
    }
  }, [activeTab?.url, activeTab?.id, urlFocused, activeTabUrlRef, setUrlInput]);

  const handleLaunchBrowser = async (initialUrl?: string) => {
    if (starting) return;
    setStarting(true);
    setError(null);
    try {
      const s = await jarvisClient.startSharedBrowser();
      browserActions.setStatus(s);
      let targetId = s.active_target_id ?? s.tabs[0]?.id ?? null;
      if (initialUrl || isThreadIsolated) {
        const cleanUrl = initialUrl ? normalizeUrl(initialUrl) : "about:blank";
        if (cleanUrl) {
          const tab = await jarvisClient.newBrowserTab(cleanUrl, {
            thread_id: threadId ?? undefined,
            label: threadTitle ?? undefined,
            isolated: isThreadIsolated,
          });
          targetId = tab.id;
          lastManualTabSwitchAtRef.current = Date.now();
          lastServerTargetIdRef.current = targetId;
          setUrlInput(cleanUrl === "about:blank" ? "" : cleanUrl);
          await refreshStatus();
        }
      } else if (targetId && threadId) {
        const claimed = await jarvisClient
          .setBrowserTabOwner(targetId, {
            thread_id: threadId,
            label: threadTitle ?? undefined,
            is_agent_tab: false,
          })
          .catch(() => null);
        if (claimed) browserActions.setStatus(claimed);
      }
      lastServerTargetIdRef.current = targetId;
      selectAndRememberTab(targetId);
      setEmptyUrlInput("");
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setStarting(false);
    }
  };

  const handleStopBrowser = async () => {
    setMenuOpen(false);
    try {
      closeWs();
      const s = await jarvisClient.stopSharedBrowser();
      browserActions.setStatus(s);
      selectAndRememberTab(null);
      setFrameSrc(null);
      setWsState("idle");
      setPickMode(false);
      setHoverElement(null);
      setPickedElement(null);
      setDrawerTab("none");
      setConsoleLogs([]);
      setNetworkEntries([]);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleNavigateSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    const targetUrl = normalizeUrl(urlInput);
    if (!targetUrl) return;
    setUrlInput(targetUrl);
    setUrlFocused(false);

    if (!status?.running) {
      await handleLaunchBrowser(targetUrl);
      return;
    }
    if (isOtherThreadTab && threadId) {
      try {
        const tab = await jarvisClient.newBrowserTab(targetUrl, {
          thread_id: threadId,
          label: threadTitle ?? undefined,
          isolated: isThreadIsolated,
        });
        lastManualTabSwitchAtRef.current = Date.now();
        lastServerTargetIdRef.current = tab.id;
        selectAndRememberTab(tab.id);
        await refreshStatus();
        viewportRef.current?.focus();
      } catch (err) {
        setError(err instanceof Error ? err.message : String(err));
      }
      return;
    }
    if (activeTabId && threadId && !activeTab?.owner_thread_id) {
      void jarvisClient
        .setBrowserTabOwner(activeTabId, {
          thread_id: threadId,
          label: threadTitle ?? undefined,
          is_agent_tab: false,
        })
        .then((s) => browserActions.setStatus(s))
        .catch(() => {});
    }
    sendWs({ type: "navigate", url: targetUrl });
    viewportRef.current?.focus();
  };

  const handleNewTab = async () => {
    try {
      const tab = await jarvisClient.newBrowserTab("about:blank", {
        thread_id: threadId ?? undefined,
        label: threadTitle ?? undefined,
        isolated: isThreadIsolated,
      });
      lastManualTabSwitchAtRef.current = Date.now();
      lastServerTargetIdRef.current = tab.id;
      selectAndRememberTab(tab.id);
      setUrlInput("");
      setFrameSrc(null);
      setConsoleLogs([]);
      setNetworkEntries([]);
      await refreshStatus();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleAttachActiveTabToThread = async () => {
    if (!activeTabId || !threadId) return;
    try {
      const s = await jarvisClient.setBrowserTabOwner(activeTabId, {
        thread_id: threadId,
        label: threadTitle ?? undefined,
        is_agent_tab: false,
      });
      browserActions.setStatus(s);
      emitToast({ kind: "ok", title: "Tab attached to this thread" });
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleSelectTab = async (id: string) => {
    lastManualTabSwitchAtRef.current = Date.now();
    lastServerTargetIdRef.current = id;
    selectAndRememberTab(id);
    setFrameSrc(null);
    setConsoleLogs([]);
    setNetworkEntries([]);
    setHoverElement(null);
    setPickedElement(null);
    try {
      const s = await jarvisClient.activateBrowserTab(id);
      browserActions.setStatus(s);
    } catch {
      // ignore
    }
  };

  const handleCloseTab = async (id: string, e: React.MouseEvent) => {
    e.stopPropagation();
    try {
      lastManualTabSwitchAtRef.current = Date.now();
      const s = await jarvisClient.closeBrowserTab(id);
      browserActions.setStatus(s);
      if (activeTabId === id) {
        const nextThreadTab = threadId
          ? s.tabs.find((t) => t.owner_thread_id === threadId)?.id ?? null
          : null;
        const nextId = nextThreadTab ?? s.active_target_id ?? s.tabs[0]?.id ?? null;
        lastServerTargetIdRef.current = nextId;
        selectAndRememberTab(nextId);
        setFrameSrc(null);
      }
    } catch {
      // ignore
    }
  };

  const allTabs = status?.tabs ?? [];
  const threadTabs = useMemo(
    () => (threadId ? allTabs.filter((t) => t.owner_thread_id === threadId) : allTabs),
    [allTabs, threadId]
  );
  const hasOtherTabs = threadId ? allTabs.length > threadTabs.length : false;
  const effectiveShowAllTabs = tabScope === "all" || threadTabs.length === 0;
  const visibleTabs = useMemo(() => {
    if (effectiveShowAllTabs) return allTabs;
    if (activeTabId && !threadTabs.some((t) => t.id === activeTabId)) {
      const sel = allTabs.find((t) => t.id === activeTabId);
      return sel ? [...threadTabs, sel] : threadTabs;
    }
    return threadTabs;
  }, [effectiveShowAllTabs, allTabs, threadTabs, activeTabId]);

  return {
    threadTitleById,
    activeTab,
    activeTabOwnerThreadId,
    effectiveControlThreadId,
    activeViewHandoff,
    isHumanInControl,
    isAgentActivelyDriving,
    handoffOwnerThreadId,
    handoffReason,
    isOtherThreadTab,
    otherThreadTitle,
    isOtherThreadHandoff,
    handoffThreadTitle,
    activeDriverName,
    hudLabel,
    drivingOtherThreadTitle,
    allTabs,
    threadTabs,
    hasOtherTabs,
    visibleTabs,
    handleLaunchBrowser,
    handleStopBrowser,
    handleNavigateSubmit,
    handleNewTab,
    handleAttachActiveTabToThread,
    handleSelectTab,
    handleCloseTab,
  };
}
